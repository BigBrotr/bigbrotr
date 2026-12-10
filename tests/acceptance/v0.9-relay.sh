#!/bin/sh
# v0.9 exit, row 3 of docs/EXIT.md#v0.9: the archive relay (docs/spec/api.md#archive-relay), on the staging stack
# (/work/staging, project bigbrotr-staging). Pass values, as the row gives them:
# - the relay returns the events HTTP returns on the 1,000 filters of crates/serve/tests/data/filters-1000.jsonl;
# - strfry syncs from the archive relay with NIP-77.
# Independent clients: websocat 1.14 (the WebSocket client; it adds the `Authorization: Bearer` header of the ops
# token, docs/spec/api.md#access, which strfry cannot send) and strfry 1.1.3 in Docker (dockurr/strfry, pinned by
# digest), with python3 (standard library) for the comparison and tests/acceptance/oracle/oracle.py for the NIP-01 id
# and BIP-340 signature check. collect is stopped while the script runs, so the record does not change between the two
# reads of one filter, and started again at the end; nothing is written to the record. No event goes to any relay.
# Part 1, for each filter (one JSON filter object per line): the client sends REQ and keeps every EVENT up to EOSE;
# HTTP (POST /v1/events/query, docs/spec/api.md#res-events) is walked page by page in its order (created_at DESC).
# The relay applies the filter's limit (default 100, at most 500: max_limit) and serves only what the archive relay
# serves: `full` events that are not deleted, vanished, expired or replaced. So:
# - every relay event is an HTTP item with the same id, pubkey, created_at, kind, tags, content and sig, and its id is
#   the sha256 of its NIP-01 serialization (the signature is checked on the first event of each filter);
# - every HTTP item the relay did not send, before the relay's limit is reached (created_at above the oldest event the
#   relay sent, or any created_at when the relay sent fewer than its limit), is explained by its own event document
#   (GET /v1/events/{id}): a level other than `full`, or a mark deleted, vanished, expired or replaced: 0 other;
# - a filter the relay ends with CLOSED is one HTTP refuses (an error status) or, for "unsupported:", one whose HTTP
#   items are all at a level other than `full`; a filter HTTP refuses gets no event from the relay;
# - limit 0: no event before EOSE.
# A filter that disagrees is read again once (both surfaces) before it counts.
# Part 2: a window of past created_at with at least 1,000 events (widened from 1 h), read from the relay by a REQ walk
# paged on `until`; a strfry with an empty database runs `strfry sync <relay> --filter <window> --dir down`:
# - exit 0, and the set it reconciled ("Set reconcile complete. Have 0 need N") holds N = the events of the walk;
# - the events strfry stored (`strfry scan`) are exactly the ids of the walk, and strfry rejected none (its limits are
#   set above the archive's: events up to 1 MiB, any created_at).
# The script prints counts and filter line numbers only, never the bytes of an event.
# Stopping collect breaks a long run on the same stack (docs/EXIT.md, Runs): while one runs, DC names another staging
# stack (its own Compose project) with the build under test.
set -eu
FILTERS=crates/serve/tests/data/filters-1000.jsonl
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
STAGING=${STAGING:-/work/staging/current}
SERVE=${SERVE:-http://127.0.0.1:7070}
DC=${DC:-docker compose -p bigbrotr-staging}
name=v0.9-relay
fail() { echo "$name: $*" >&2; exit 1; }

test -s "$FILTERS" || fail "$FILTERS does not exist yet (lane serve): no filter set, so not passed"
[ "$(grep -c . "$FILTERS")" = 1000 ] || fail "$FILTERS does not hold 1,000 filters"
command -v websocat > /dev/null || fail "websocat is not installed (the independent WebSocket client)"
TOKEN=${TOKEN:-$(awk '$1 == "ops" { print $2 }' "$STAGING/secrets/serve_tokens" 2> /dev/null)}
[ -n "$TOKEN" ] || fail "no ops token in $STAGING/secrets/serve_tokens (set STAGING or TOKEN)"
export TOKEN SERVE
relay=$(echo "$SERVE" | sed 's|^http|ws|')/relay
curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "$SERVE/relay" 2> /dev/null \
  | jq -e '.supported_nips | index(77)' > /dev/null \
  || fail "no archive relay with NIP-77 at $relay (its NIP-11 supported_nips): not built or not running"

dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$name.XXXXXX")
proxy=
cleanup() {
  [ -z "$proxy" ] || kill "$proxy" 2> /dev/null || true
  $DC start collect > /dev/null 2>&1 || echo "$name: start collect again by hand: $DC start collect" >&2
  rm -rf "$dir"
}
trap cleanup EXIT
$DC stop collect > /dev/null 2>&1 || fail "cannot stop collect on the staging stack"

# Part 1: the relay against HTTP, filter by filter.
python3 - "$FILTERS" "$relay" > "$dir/part1.txt" <<'EOF' || { cat "$dir/part1.txt" >&2; fail "the relay does not return the events HTTP returns"; }
import hashlib, json, os, select, subprocess, sys, urllib.error, urllib.request
sys.path.insert(0, "tests/acceptance/oracle")
import oracle
path, relay = sys.argv[1], sys.argv[2]
serve, token = os.environ["SERVE"], os.environ["TOKEN"]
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

def items(f, page):
    """Every HTTP item of filter f in order, page after page; None when a page fails."""
    while True:
        yield from page["items"]
        if not page.get("next") or not page["items"]:
            return
        status, page = http("POST", "/v1/events/query", {"filter": f, "cursor": page["next"]})
        if status != 200:
            yield None
            return

def judge(n, f, stats):
    """None when the relay agrees with HTTP on filter f, else the reason."""
    want = min(f.get("limit", 100), 500)
    evs, closed = req("f%d" % n, f)
    if want == 0:
        return None if not evs and closed is None else "limit 0 gave events or CLOSED"
    page_filter = dict(f, limit=500)
    status, page = http("POST", "/v1/events/query", {"filter": page_filter})
    if closed is not None:
        if status >= 400:
            stats["closed"] += 1; return None
        if closed.startswith("unsupported:") and all(x.get("level") != "full" for x in page["items"]):
            stats["closed"] += 1; return None
        return "CLOSED (%s) while HTTP answers %d" % (closed.split(":")[0], status)
    if status >= 400:
        return "HTTP %d while the relay sent %d events" % (status, len(evs))
    got = {e.get("id"): e for e in evs}
    if len(got) != len(evs):
        return "the relay sent an id twice"
    if len(evs) > want:
        return "the relay sent %d events over its limit %d" % (len(evs), want)
    low = min((e["created_at"] for e in evs), default=None)
    full = len(evs) == want
    seen = set()
    for x in items(page_filter, page):
        if x is None:
            return "an HTTP page failed"
        if full and x["created_at"] < low:
            break  # HTTP is in created_at DESC order: every relay event came before this item
        i = x["id"]
        if i in got:
            e = got[i]
            if any(e.get(k) != x.get(k) for k in FIELDS):
                return "event %s differs from its HTTP item" % i
            ser = oracle.serial(e)
            if ser is None or hashlib.sha256(ser.encode()).hexdigest() != i:
                return "event %s: the id is not the sha256 of its serialization" % i
            if not seen and not oracle.valid(e):
                return "event %s: the signature does not verify" % i
            seen.add(i)
        elif not full or x["created_at"] > low:
            why = unservable(i)
            if why is None:
                return "HTTP item %s has no event document" % i
            if why is False:
                return "HTTP item %s is servable and the relay did not send it" % i
            stats["explained"][why] = stats["explained"].get(why, 0) + 1
    if len(seen) != len(got):
        return "%d relay events are not in the HTTP answer" % (len(got) - len(seen))
    stats["events"] += len(evs)
    return None

stats = {"events": 0, "closed": 0, "explained": {}}
bad = []
for n, l in enumerate(open(path), 1):
    f = json.loads(l)
    if not isinstance(f, dict):
        print("line %d is not one JSON filter object" % n); sys.exit(1)
    why = judge(n, f, stats)
    if why is not None:
        why = judge(n, f, stats)  # read once more: a change of the record between the two reads
    if why is not None:
        bad.append((n, why))
ws.stdin.close(); ws.terminate()
print("1,000 filters: %d events equal on both surfaces, %d filters CLOSED where HTTP refuses, HTTP items not served: %s"
      % (stats["events"], stats["closed"], json.dumps(stats["explained"], sort_keys=True)))
for n, why in bad[:20]:
    print("line %d: %s" % (n, why))
sys.exit(1 if bad else 0)
EOF
cat "$dir/part1.txt"

# Part 2: strfry syncs a window from the archive relay with NIP-77.
proxy_port=$((20000 + $$ % 20000))
websocat -E -t -B 2097152 "ws-l:127.0.0.1:$proxy_port" "$relay" -H "Authorization: Bearer $TOKEN" > /dev/null 2>&1 &
proxy=$!
python3 - "$relay" > "$dir/walk.txt" <<'EOF' || { cat "$dir/walk.txt" >&2; fail "the REQ walk of the window failed"; }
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
        elif m[0] in ("EOSE", "CLOSED") and m[1] == "w":
            break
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
[ "$walked" -ge 1000 ] || fail "the window $window holds $walked events on the relay, under 1,000"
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
[ "$code" = 0 ] || fail "strfry sync from the archive relay exited $code"
need=$(sed -n 's/^Set reconcile complete. Have [0-9]* need \([0-9]*\)$/\1/p' "$dir/strfry.txt")
rejected=$(grep -c '^rejected ' "$dir/strfry.txt" || true)
sed -n 's/^stored //p' "$dir/strfry.txt" | sort -u > "$dir/stored.ids"
stored=$(grep -c . "$dir/stored.ids" || true)
echo "$name: window $window: relay walk $walked events; strfry reconciled need ${need:-none}, stored $stored, rejected $rejected"
[ -n "$need" ] || fail "strfry did not finish a NIP-77 reconcile with the archive relay"
[ "$need" = "$walked" ] || fail "the NIP-77 set (need $need) is not the set the relay serves by REQ ($walked)"
[ "$rejected" = 0 ] || { sed -n 's/^rejected //p' "$dir/strfry.txt" | sort | uniq -c >&2; fail "strfry rejected $rejected events of the archive relay"; }
cmp -s "$dir/stored.ids" "$dir/walk.ids" \
  || fail "strfry stored $(comm -23 "$dir/stored.ids" "$dir/walk.ids" | grep -c .) ids the walk lacks and lacks $(comm -13 "$dir/stored.ids" "$dir/walk.ids" | grep -c .) ids of the walk"
echo "$name: the relay equals HTTP on 1,000 filters; strfry synced $stored events from the archive relay with NIP-77"
