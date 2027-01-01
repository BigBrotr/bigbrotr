#!/bin/sh
# Does the archive relay (docs/spec/api.md#archive-relay) say what HTTP says, does another relay sync from it, and does the
# sync stay in its memory?
#   sh tests/acceptance/relay.sh [FOLDER]   FOLDER is the install folder of a stack with `memory = "3GB"`, the default parts,
#                                           and more events than the cap of a session (default: /data/staging-2/current)
# The script stops collect there, so that all reads see one record, and starts it again at its end. It never runs beside a
# long run. Nothing is written to the record, no event goes to a relay, and the bytes of an event are never printed.
# 1. The relay equals HTTP on the 1,000 filters of crates/serve/tests/data/filters-1000.jsonl, by the rule of
#    docs/spec/api.md#relay-equals-http. For each filter:
#    - the events up to EOSE are, field by field and in order, the first `limit` servable items of POST /v1/events/query
#      (level `full`, not replaced), read on by the cursor until there are `limit` of them;
#    - an own event (a row of own_events, by the script's own SQL) may stand among them only when the filter names its author
#      and its stored bytes match the filter; it is merged by created_at DESC, id ASC under the one `limit`, and the
#      older version at its address goes;
#    - a filter that HTTP refuses gets CLOSED: `invalid:` for a 400, `blocked:` for a 422;
#    - a filter whose kinds are all stored `lean` or `meta` gets CLOSED `unsupported:`, and no item of HTTP is `full`;
#    - more than 0 events and more than 0 filters with an answer are compared.
# 2. strfry syncs a window of at least 1 event by NIP-77 from an empty database, and then holds each id that REQ gives for it.
# 3. The memory of NIP-77, with sessions of strfry "at the cap": 0.99 to 1 times the limit that the server names. At each
#    start of serve memory.max and the peak are at most its part of memory, and oom_kill is 0:
#    - with `memory = "3GB"`: 1 session completes; 2 open together complete; of 16 at one moment each completes or gets
#      `rate-limited`, at least one completes, and each refused one completes when it asks again;
#    - with `memory = "4GB"` and `serve = "850MB"` (docs/spec/api.md#sync-memory): 16, all open together for 1 s or more, complete.
#    "Open" is from the first to the last NEG-MSG of serve, by the clock of the host, so a serve that runs one session
#    after the other fails. The peak is reported.
# serve is reached on the Compose network, where each of the 16 strfry has an address of its own (serve allows 8 connections
# an address). strfry cannot send a token, so a websocat beside it does.
# Tools: docker compose, websocat (a static binary, mounted into the containers), curl, jq, python3, git, comm.
set -eu
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need docker "docker compose" websocat curl jq python3 git comm
FILTERS=crates/serve/tests/data/filters-1000.jsonl
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
WEBSOCAT=$(command -v websocat)
SHARE=268435456   # the part of serve at 3 GB (docs/spec/config.md#shares)
staging "${1:-/data/staging-2/current}"; STACK=$DIR
dc() { (cd "$STACK" && docker compose "$@"); }
s=$(sha) || exit 1
same_build "$STACK" serve
for r in "$RUNS"/*/RUN_START; do
  [ ! -f "$r" ] || [ -z "$(find "$(dirname "$r")" -type f -mmin -10 | head -n 1)" ] || acc_fail "a long run uses this stack: $(dirname "$r") was written in the last 10 minutes"
done
sed -n '/^\[resources\]/,/^\[/p' "$STACK/bigbrotr.toml" | grep -Eq '^memory *= *"3GB"' || acc_fail "$STACK/bigbrotr.toml has no [resources] memory = \"3GB\""
! grep -Eq '^[^#]*memory_parts' "$STACK/bigbrotr.toml" || acc_fail "$STACK/bigbrotr.toml sets a part of memory by hand"
TOKEN=$(awk '$1 == "ops" { print $2 }' "$STACK/secrets/serve_tokens" 2> /dev/null)
[ -n "$TOKEN" ] || acc_fail "no ops token in $STACK/secrets/serve_tokens"

dir=$(mktemp -d "${TMPDIR:-/tmp}/acc-relay.XXXXXX")
c0=bbacc-relay-$$; restart=""; changed=""
cleanup() {
  docker ps -aq --filter "name=$c0-" | xargs -r docker rm -f > /dev/null 2>&1 || true
  if [ -n "$changed" ]; then
    cat "$dir/bigbrotr.toml" > "$STACK/bigbrotr.toml"
    (up "$STACK" serve) || echo "$ACC_NAME: the configuration of $STACK is back; start its serve by hand" >&2
  fi
  [ -z "$restart" ] || dc start collect > /dev/null 2>&1 || echo "$ACC_NAME: start collect in $STACK by hand" >&2
  rm -rf "$dir"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP   # dash runs the EXIT trap only on exit

git show "$s:$FILTERS" > "$dir/filters.jsonl" || acc_fail "no $FILTERS in $s"
jq -e -s 'length == 1000 and all(.[]; type == "object" and ((.limit // 100) | type == "number" and . <= 500))' "$dir/filters.jsonl" > /dev/null \
  || acc_fail "$FILTERS is not 1,000 filters with a limit of at most 500"
# A way from this host to serve:7070 on the default network of the stack.
net=$(docker network ls --filter "label=com.docker.compose.project=$(dc config --no-interpolate --format json | jq -r .name)" --filter label=com.docker.compose.network=default --format '{{.Name}}' | head -n 1)
[ -n "$net" ] || acc_fail "$STACK has no default network"
docker run -d --rm --network "$net" --name "$c0-way" -p 127.0.0.1::7070 -v "$WEBSOCAT:/usr/local/bin/websocat:ro" \
  --entrypoint websocat "$STRFRY" -b tcp-l:0.0.0.0:7070 tcp:serve:7070 > /dev/null || acc_fail "no way to serve on the network $net"
addr=$(docker port "$c0-way" 7070 | head -n 1)
SERVE=http://$addr; relay=ws://$addr/relay
export TOKEN SERVE
nip11() { curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "$SERVE/relay" 2> /dev/null; }
i=0
until nip11 | jq -e '.supported_nips | index(77)' > /dev/null; do i=$((i + 1)); [ $i -le 10 ] || acc_fail "the NIP-11 document of the archive relay does not list NIP-77"; sleep 1; done
if dc ps --status running --status restarting --services | grep -qx collect; then restart=1; fi
dc stop collect > /dev/null 2>&1 || acc_fail "collect does not stop"

# 1. The relay against HTTP.
python3 - "$dir/filters.jsonl" "$relay" "$STACK/bigbrotr.toml" "$STACK" > "$dir/part1.txt" <<'EOF' || { cat "$dir/part1.txt" >&2; acc_fail "the relay does not return the events HTTP returns"; }
import hashlib, json, os, re, select, subprocess, sys, time, tomllib, urllib.error, urllib.request
sys.path.insert(0, "tests/acceptance/oracle")
import oracle
path, relay, toml_path, stack = sys.argv[1:5]
serve, token = os.environ["SERVE"], os.environ["TOKEN"]
FIELDS = ("id", "pubkey", "created_at", "kind", "tags", "content", "sig")
HEX64 = re.compile(r"[0-9a-f]{64}")

def sql(engine, q):
    """The rows of the script's own SQL on the stack, through lib.sh ch or pg; one list of words per row."""
    r = subprocess.run(["sh", "-c", '. tests/acceptance/lib.sh && "$0" "$1" "$2"', engine, stack, q],
                       capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError("%s query failed: %s" % (engine, r.stderr.strip()[:300]))
    return [l.split(" ") for l in r.stdout.splitlines() if l]

def own_rows(col, vals):
    """{id: (pubkey, event)} of the rows of own_events now whose `col` (id or pubkey) is one of vals; event is the
    parsed stored JSON."""
    vals = sorted({v for v in vals if isinstance(v, str) and HEX64.fullmatch(v)})
    if not vals:
        return {}
    rows = sql("pg", "SELECT encode(id, 'hex'), encode(pubkey, 'hex'), encode(event, 'hex') FROM own_events"
                     " WHERE %s IN (%s)" % (col, ", ".join("decode('%s', 'hex')" % v for v in vals)))
    return {r[0]: (r[1], json.loads(bytes.fromhex(r[2]))) for r in rows}

def matches(f, e):
    """NIP-01: the event matches the filter (ids, authors, kinds, since, until, #<letter>; limit is no condition)."""
    if "ids" in f and e.get("id") not in f["ids"]:
        return False
    if "authors" in f and e.get("pubkey") not in f["authors"]:
        return False
    if "kinds" in f and e.get("kind") not in f["kinds"]:
        return False
    if "since" in f and e.get("created_at", -1) < f["since"]:
        return False
    if "until" in f and e.get("created_at", -1) > f["until"]:
        return False
    for key, vals in f.items():
        if len(key) == 2 and key[0] == "#":
            have = {t[1] for t in e.get("tags", []) if len(t) > 1 and t[0] == key[1]}
            if not have & set(vals):
                return False
    return True

def full_rows(f):
    """The script's own count of `full` rows of bigbrotr.events FINAL with the filter's kinds, ids, authors, since and
    until: a superset of the filter's `full` events (its tag conditions are left out)."""
    where = ["level = 'full'", "kind IN (%s)" % ", ".join(str(int(k)) for k in f["kinds"])]
    for key, col in (("ids", "id"), ("authors", "pubkey")):
        if key in f:
            vals = [v for v in f[key] if isinstance(v, str) and HEX64.fullmatch(v)]
            if not vals:
                return 0
            where.append("%s IN (%s)" % (col, ", ".join("unhex('%s')" % v for v in vals)))
    if isinstance(f.get("since"), int):
        where.append("created_at >= %d" % f["since"])
    if isinstance(f.get("until"), int):
        where.append("created_at <= %d" % f["until"])
    return int(sql("ch", "SELECT count() FROM bigbrotr.events FINAL WHERE " + " AND ".join(where))[0][0])

# The stored level of a kind by [collect] default and [collect.kinds] (docs/spec/config.md#kinds): a number beats a
# range, a narrower range a wider one, a range beats `encrypted`, `encrypted` a class, a class `default`; ephemeral
# kinds are `skip` unless a number or a range names them.
with open(toml_path, "rb") as fh:
    collect = tomllib.load(fh).get("collect", {})
rules = collect.get("kinds", {})
ENCRYPTED = {4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234}

def level(k):
    if str(k) in rules:
        return rules[str(k)]
    ranges = []
    for key, v in rules.items():
        a, sep, b = key.partition("-")
        if sep and a.isdigit() and b.isdigit() and int(a) <= k <= int(b):
            ranges.append((int(b) - int(a), v))
    if ranges:
        return min(ranges)[1]
    if 20000 <= k < 30000:
        return "skip"
    if k in ENCRYPTED:
        return rules.get("encrypted", "lean")
    if k in (1, 2) or 4 <= k < 45 or 1000 <= k < 10000:
        cls = "regular"
    elif k in (0, 3) or 10000 <= k < 20000:
        cls = "replaceable"
    elif 30000 <= k < 40000:
        cls = "addressable"
    else:
        cls = None
    if cls in rules:
        return rules[cls]
    return collect.get("default", "full")

def lean_only(f):
    ks = f.get("kinds")
    return (isinstance(ks, list) and len(ks) > 0
            and all(isinstance(k, int) and level(k) in ("lean", "meta") for k in ks))

def address(e):
    """The coordinate of a replaceable or addressable event (docs/spec/data.md#current-state), else None."""
    k = e.get("kind")
    if k in (0, 3) or 10000 <= k < 20000:
        return (k, e.get("pubkey"))
    if 30000 <= k < 40000:
        d = next((t[1] if len(t) > 1 else "" for t in e.get("tags", []) if t and t[0] == "d"), "")
        return (k, e.get("pubkey"), d)
    return None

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
    """The events before EOSE or CLOSED, and the CLOSED reason (None after EOSE)."""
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
    """(status, document); a 503 is asked again after its Retry-After, 10 times at most."""
    for _ in range(10):
        rq = urllib.request.Request(serve + url, method=method, data=None if body is None else json.dumps(body).encode(),
                                    headers={"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(rq, timeout=120) as r:
                return r.status, json.load(r)
        except urllib.error.HTTPError as e:
            if e.code != 503:
                return e.code, None
            try:
                wait = int(e.headers.get("Retry-After") or 1)
            except ValueError:
                wait = 1
            time.sleep(min(max(wait, 1), 30))
    return 503, None

docs = {}   # the events of one filter, with their level and their marks: judge() empties it (a newer version can replace an event during the run)

def doc(i):
    if i not in docs:
        s, d = http("GET", "/v1/events?ids=" + i)
        docs[i] = next(iter(d["items"]), None) if s == 200 else None
    return docs[i]

def unservable(i):
    """None: no such event; False: servable; else the reason it is taken out."""
    d = doc(i)
    if d is None:
        return None
    if d.get("level") != "full":
        return "level " + str(d.get("level"))
    return "replaced" if (d.get("marks") or {}).get("replaced") else False

def judge(n, f, stats):
    """None when the relay equals HTTP on filter f (docs/spec/api.md#relay-equals-http), else the reason."""
    docs.clear()
    authors = [a for a in f.get("authors") or [] if isinstance(a, str)]
    own = own_rows("pubkey", authors)    # before the REQ: a row census replaces or removes during it stays known
    evs, closed = req("f%d" % n, f)
    # A list over HTTP with no `until` ends 15 minutes after its request; the relay has no such end (api.md#newest).
    asked = {"until": 18446744073709551615, **f}
    status, page = http("POST", "/v1/events/query", {"filter": asked})
    lean = lean_only(f)
    if status in (400, 422):
        prefix = "invalid:" if status == 400 else "blocked:"
        if evs:
            return "HTTP refuses (%d) and the relay sent %d events" % (status, len(evs))
        if closed is None:
            return "HTTP refuses (%d) and the relay sent EOSE, not CLOSED" % status
        if closed.startswith(prefix) or (lean and closed.startswith("unsupported:")):
            stats["closed"] += 1
            return None
        return "HTTP refuses (%d) and the relay's CLOSED has the prefix '%s', not '%s'" % (status, closed.split(":")[0], prefix)
    if status != 200 or page is None:
        return "HTTP answers %d, not 200 and not a refusal (400, 422)" % status
    if lean:
        if evs or closed is None or not closed.startswith("unsupported:"):
            return ("its kinds are all stored lean or meta, and the relay sent %d events and %s, not CLOSED unsupported:"
                    % (len(evs), "EOSE" if closed is None else "CLOSED '%s'" % closed.split(":")[0]))
        k = 1
        while True:
            full = [x.get("id") for x in page["items"] if x.get("level") == "full"]
            if full:
                return "its kinds are all stored lean or meta, and HTTP item %s (page %d) is at level full" % (full[0], k)
            if not page["items"] or not page.get("next"):
                break
            if k == 1 and full_rows(f) == 0:   # no later page can hold a `full` item
                break
            status, page = http("POST", "/v1/events/query", {"filter": asked, "cursor": page["next"]})
            k += 1
            if status != 200 or page is None:
                return "HTTP answers %d to page %d (by the cursor)" % (status, k)
        stats["pages"] += k
        stats["unsupported"] += 1
        return None
    if closed is not None:
        return "CLOSED '%s' while HTTP answers 200" % closed.split(":")[0]
    own.update(own_rows("id", (e.get("id") for e in evs)))   # after the REQ: a newer own event of census is in it
    if len({e.get("id") for e in evs}) != len(evs):
        return "the relay sent an id more than once"
    own_only = []
    for e in evs:
        if e.get("id") not in own or unservable(e["id"]) is False:
            continue               # a stored event, or an own id with a servable stored copy: compared as it is
        pubkey, o = own[e["id"]]
        if pubkey not in authors:
            return "own event %s in the answer, and the filter's authors does not name its key" % e["id"]
        if not matches(f, o):
            return "own event %s in the answer, and its stored bytes do not match the filter" % e["id"]
        if any(e.get(f2) != o.get(f2) for f2 in FIELDS):
            return "own event %s: the relay's copy differs from the stored bytes of own_events" % e["id"]
        own_only.append(o)         # its stored bytes, equal to the relay's copy
    stats["own"] += len(own_only)
    newer = {}
    for o in own_only:
        a = address(o)
        if a is not None:
            newer[a] = o
    limit = f.get("limit", 100)
    want, k = [], 1
    while True:
        for x in page["items"]:
            if len(want) >= limit:
                break
            why = unservable(x["id"])
            if why is None:
                return "HTTP item %s is not found by its id" % x["id"]
            o = newer.get(address(x)) if why is False else None
            if o is not None and (o["created_at"], -int(o["id"], 16)) > (x["created_at"], -int(x["id"], 16)):
                why = "older than an own event"
            if why is False:
                want.append(x)
            else:
                stats["taken_out"][why] = stats["taken_out"].get(why, 0) + 1
        if len(want) >= limit or not page["items"] or not page.get("next"):
            break
        status, page = http("POST", "/v1/events/query", {"filter": asked, "cursor": page["next"]})
        k += 1
        if status != 200 or page is None:
            return "HTTP answers %d to page %d (by the cursor)" % (status, k)
    stats["pages"] += k
    # One `limit` for the whole filter: the servable HTTP items and the own events, created_at DESC, then id ASC.
    expect = sorted(want + own_only, key=lambda x: (-x.get("created_at", 0), x.get("id", "")))[:limit]
    if len(evs) != len(expect):
        return ("the relay sent %d events (%d own), and %d are expected (%d servable HTTP items and %d own events, cut at"
                " limit %d)" % (len(evs), len(own_only), len(expect), len(want), len(own_only), limit))
    for j, (e, x) in enumerate(zip(evs, expect)):
        if any(e.get(f2) != x.get(f2) for f2 in FIELDS):
            return "event %d of the relay (%s) differs from expected event %d (%s, %s)" % (
                j, e.get("id"), j, x.get("id"), "own" if any(x is o for o in own_only) else "HTTP")
        ser = oracle.serial(e)
        if ser is None or hashlib.sha256(ser.encode()).hexdigest() != e["id"]:
            return "event %s: the id is not the sha256 of its serialization" % e["id"]
        if j == 0 and not oracle.valid(e):
            return "event %s: the signature does not verify" % e["id"]
    stats["events"] += len(evs) - len(own_only)
    stats["servable"] += 1 if want else 0
    return None

stats = {"events": 0, "servable": 0, "closed": 0, "unsupported": 0, "own": 0, "pages": 0, "taken_out": {}}
bad = []
n = 0
with open(path) as fh:
    for n, l in enumerate(fh, 1):
        why = judge(n, json.loads(l), stats)
        if why is not None:
            bad.append((n, why))
ws.stdin.close(); ws.terminate()
print("%d filters: %d events equal on both surfaces in %d filters with servable items (%d HTTP pages read), %d filters"
      " CLOSED where HTTP refuses, %d CLOSED unsupported (kinds stored lean or meta), HTTP items taken out: %s,"
      " own events of the relay merged with HTTP's items: %d"
      % (n, stats["events"], stats["servable"], stats["pages"], stats["closed"], stats["unsupported"],
         json.dumps(stats["taken_out"], sort_keys=True), stats["own"]))
for n, why in bad[:20]:
    print("line %d: %s" % (n, why))
if len(bad) > 20:
    print("and %d lines more" % (len(bad) - 20))
print("floor %d %d" % (stats["events"], stats["servable"]))
sys.exit(1 if bad else 0)
EOF
grep -v '^floor ' "$dir/part1.txt"
floor=$(sed -n 's/^floor //p' "$dir/part1.txt")
check "${floor% *}" ">" 0 "events compared between the relay and HTTP on the 1,000 filters"
check "${floor#* }" ">" 0 "filters whose HTTP answer has servable items"

# 2. strfry syncs a window from the archive relay with NIP-77.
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
closed = ""
def page(f, sub):
    """The events of one REQ up to EOSE, or None after CLOSED (its text in `closed`)."""
    global closed
    send(["REQ", sub, f])
    evs = []
    while True:
        m = line()
        if m[0] == "EVENT" and m[1] == sub:
            evs.append(m[2])
        elif m[0] == "EOSE" and m[1] == sub:
            send(["CLOSE", sub])
            return evs
        elif m[0] == "CLOSED" and m[1] == sub:
            closed = "%s: %s" % (json.dumps(f), m[2] if len(m) > 2 else "")
            return None
newest = page({"limit": 1}, "n")       # None (CLOSED): search back from now
if newest == []:
    print("the relay serves no event (REQ limit 1)"); sys.exit(1)
until = newest[0]["created_at"] if newest else int(time.time())

# The walk: REQ pages of 500 back from `until`, each inside a bounded window {since: lo, until: u} (api.md#read-paths:
# only since / until is inside the budget only for short windows). The window starts at 1 h; it is doubled after it is
# read to its end (a page of fewer than 500 events) and halved when the relay answers CLOSED (down to 1 s). The walk
# stops at 1,000 ids or after the window that starts at created_at 0. Every event from `low`, the oldest created_at
# read, up to `until` is read: a page holds the newest 500 events of its window, the next page ends at the oldest
# created_at of the page before, and the second `low` is read alone at the end.
ids, low, u, span = {}, None, until, 3600
wn = iter(range(1 << 30))   # a new subscription id per page: a late CLOSED of the page before is not its answer
while len(ids) < 1000:
    lo = max(0, u - span)
    evs = page({"since": lo, "until": u, "limit": 500}, "w%d" % next(wn))
    if evs is None:
        if span == 1:
            print("the relay closed REQ %s after %d ids: the walk cannot go on" % (closed, len(ids)))
            sys.exit(1)
        span //= 2
        continue
    for e in evs:
        ids[e["id"]] = e["created_at"]
    oldest = min((e["created_at"] for e in evs), default=None)
    if oldest is not None:
        low = oldest if low is None else min(low, oldest)
    if len(evs) < 500:                    # the window is read to its end
        if lo == 0:
            break
        u, span = lo - 1, span * 2
    elif oldest == u:
        print("more than 500 events at created_at %d: the walk cannot go on" % u); sys.exit(1)
    else:
        u = oldest
if low is None:
    print("the relay serves no event up to %d (REQ walk)" % until); sys.exit(1)
evs = page({"since": low, "until": low, "limit": 500}, "w%d" % next(wn))    # all of the oldest second
if evs is None:
    print("the relay closed REQ %s: the walk cannot go on" % closed); sys.exit(1)
if len(evs) == 500:
    print("more than 500 events at created_at %d: the walk cannot go on" % low); sys.exit(1)
for e in evs:
    ids[e["id"]] = e["created_at"]
f = {"since": low, "until": until}
ws.stdin.close(); ws.terminate()
print(json.dumps(f))
for i in sorted(ids):
    print(i)
EOF
window=$(head -n 1 "$dir/walk.txt")
tail -n +2 "$dir/walk.txt" > "$dir/walk.ids"
walked=$(grep -c . "$dir/walk.ids" || true)
check "$walked" ">" 0 "ids the relay returns for the window $window"
code=0
docker run --rm --name "$c0-sync" --network "$net" -v "$WEBSOCAT:/usr/local/bin/websocat:ro" -e TOKEN -e WINDOW="$window" \
  --entrypoint sh "$STRFRY" -c '
  websocat -E -t -B 2097152 ws-l:127.0.0.1:7777 ws://serve:7070/relay -H "Authorization: Bearer $TOKEN" > /dev/null 2>&1 &
  i=0
  until netstat -ltn | grep -q "127.0.0.1:7777 "; do i=$((i + 1)); [ $i -le 30 ] || exit 97; sleep 1; done
  cp /etc/strfry.conf.default /etc/strfry.conf && mkdir -p strfry-db
  set -- --set events.maxEventSize=1048576 --set events.maxTagValSize=1048576 --set events.maxNumTags=100000 \
         --set events.rejectEventsOlderThanSeconds=4000000000 --set events.rejectEventsNewerThanSeconds=4000000000 \
         --set events.rejectEphemeralEventsOlderThanSeconds=4000000000 --set events.ephemeralEventsLifetimeSeconds=4000000000
  code=0; ./strfry "$@" sync ws://127.0.0.1:7777 --filter "$WINDOW" --dir down > /tmp/sync.log 2>&1 || code=$?
  grep -o "Set reconcile complete. Have [0-9]* need [0-9]*" /tmp/sync.log | tail -n 1
  grep "Rejected event" /tmp/sync.log | sed -n -e "/reason: /!{s/.*/rejected (reason not logged)/p;d;}" -e "s/.*reason: /rejected /p"
  ./strfry "$@" scan "$WINDOW" 2> /dev/null | sed -n "s/.*\"id\":\"\([0-9a-f]\{64\}\)\".*/stored \1/p"
  exit $code' > "$dir/strfry.txt" || code=$?
[ "$code" != 97 ] || acc_fail "websocat does not listen in the strfry container"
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

# 3. The memory of NIP-77. All windows end at UNTIL, an hour ago.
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
  c="$c0-$i"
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
  until docker exec "$c0-$i" sh -c 'netstat -ltn | grep -q "127.0.0.1:7777 "'; do
    j=$((j + 1)); [ $j -le 30 ] || acc_fail "websocat does not listen in the strfry container $i"; sleep 1
  done
done
addrs=$(for i in $(seq 1 16); do docker inspect -f "{{(index .NetworkSettings.Networks \"$net\").IPAddress}}" "$c0-$i"; done | sort -u | grep -c .)
check "$addrs" == 16 "client addresses of the 16 sessions"
# session N [T0]: one NIP-77 session from the empty strfry N, started when the host uptime reaches T0; prints
# "<records> <uptime of its first NEG-MSG from serve> <uptime of its last NEG-MSG or NEG-ERR from serve>" ("none" for
# a missing value; "rate-limited" in place of the records when serve refused it so). A container serves one session
# after the other.
session() {
  docker exec -e WINDOW="$window" -e T0="${2:-0}" "$c0-$1" sh -c '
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
# here says that STARTED is the start that this restart made: no OOM kill came before the mark.
fresh_serve() {
  dc restart serve > /dev/null 2>&1 || acc_fail "cannot restart serve"
  i=0
  until nip11 > /dev/null; do i=$((i + 1)); [ "$i" -le 120 ] || acc_fail "serve did not answer 120 s after its restart"; sleep 1; done
  SID=$(docker inspect -f '{{.Id}}' "$(dc ps -q serve)") || acc_fail "cannot inspect serve"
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
# oom: the oom_kill count of serve since fresh_serve. An OOM kill of the main process stops serve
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
