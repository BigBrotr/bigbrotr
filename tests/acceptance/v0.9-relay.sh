#!/bin/sh
# v0.9 exit, row 3 of docs/EXIT.md#v0.9: the archive relay (docs/spec/api.md#archive-relay), on the stack
# bigbrotr-staging-2 (install folder /data/staging-2/current, docs/spec/deploy.md#staging) with collect stopped, so both
# reads see the same record (docs/EXIT.md, Runs: a row that stops collect runs on its own stack, never on /data/staging).
# Pass values, as the row gives them:
# - the relay returns the events HTTP returns on the 1,000 filters of crates/serve/tests/data/filters-1000.jsonl (read
#   from the commit under test), by the rule of docs/spec/api.md#relay-equals-http: for each filter (one NIP-01 filter
#   object per line, `limit` at most 500, default 100), the events the relay sends up to EOSE equal, field by field and
#   in order, the first `limit` servable items of POST /v1/events/query with the same filter, and with `until` =
#   18446744073709551615 where the filter has none: the items whose event
#   document (GET /v1/events/{id}) has a `level` other than `full`, or `marks.replaced`
#   true, are taken out, and the next pages are read by the cursor until `limit` items remain or the pages end;
# - own events are the events whose id is a row of PostgreSQL own_events, read by the script's own SQL: the rows of the
#   filter's `authors` before the REQ, and the rows of the answer's ids after it (census can replace or remove a row,
#   or sign a newer event, during the run); the union by id is used. An id of the relay's answer that is a row of
#   own_events and has a servable item in HTTP is sent once (docs/spec/api.md#archive-relay, Own events), so it is
#   compared as any event. Else the relay may add it only when the filter's `authors` names the row's `pubkey` and the
#   row's `event` (its stored bytes, not the relay's copy) matches the filter by NIP-01 (ids, authors, kinds, since,
#   until, #<letter>); then the relay's copy must equal the stored bytes field by field. Any other own id in the answer
#   fails. The relay has one `limit` for the own and the stored events, merged by created_at DESC, then id ASC: the
#   expected answer is the first `limit` servable HTTP items and these own events, merged in that order and cut at
#   `limit`, and the relay's whole answer must equal it in order. A stored servable copy of an older version at the
#   address of an own event in the answer is not served (docs/spec/data.md#current-state), so it is taken out of HTTP's
#   items. Any other event, also a stored copy signed by the installation's key, is compared as it is. Event documents
#   are read once per filter (a newer version can replace an event during the run);
# - the relay's CLOSED answers a filter that HTTP refuses: 400 with the prefix `invalid:`, 422 with `blocked:`; a 503
#   is asked again (Retry-After); any other status fails. No event comes before that CLOSED;
# - a filter with `kinds`, each of them stored `lean` or `meta` by [collect.kinds] of the staging bigbrotr.toml (an
#   input, resolved by the rules of docs/spec/config.md#kinds), gets CLOSED with the prefix `unsupported:` and no
#   event, and no item of HTTP's answer, on any page, is at level `full`: the items of the first page are always
#   checked; the script's own SQL counts the `full` rows of bigbrotr.events FINAL with the filter's kinds (and its ids,
#   authors, since and until), and only when that count is above 0 it reads the next HTTP pages by the cursor; it fails
#   on the first `full` item. When HTTP refuses such a
#   filter, a CLOSED with the prefix of the refusal or `unsupported:` is accepted. Any other CLOSED fails;
# - a floor, so an empty record or a filter set that matches nothing proves nothing: more than 0 events compared and
#   more than 0 filters whose HTTP answer has servable items;
# - strfry syncs from the archive relay with NIP-77: after `strfry sync <relay> --filter <window> --dir down` from an
#   empty database (exit 0), strfry holds every id the relay returns by REQ for that filter. The window ends at the
#   newest created_at the relay serves (REQ limit 1; now when that REQ is CLOSED) and starts at the oldest created_at
#   of a REQ walk back from there that stops at 1,000 ids or at created_at 0 (no COUNT, which the row does not need);
#   at least 1 id walked. The walk reads pages of 500 inside bounded windows of since / until
#   (docs/spec/api.md#read-paths: only since / until is inside the budget only for short windows): 1 h at the start,
#   doubled after a window is read to its end, halved after a CLOSED (down to 1 s, where a CLOSED fails the walk).
#   The ids compared are all the ids of the window: each page is read from the oldest created_at of the page before,
#   and the oldest second is read alone.
# Before it changes anything: serve of bigbrotr-staging-2 runs the build of the commit under test (lib.sh same_build),
# and no long run uses the stack (docs/EXIT.md, Runs: no run folder /data/staging-2/*/ with RUN_START has a file
# written in the last 10 minutes; a run's start mode writes a sample every minute).
# Serve is reached from a container on the default network of bigbrotr-staging-2, never through a port serve
# publishes (up to three staging stacks run at once): a TCP relay to serve:7070 for the clients on this host (websocat
# in that container, published on a free port of 127.0.0.1), and strfry in its own container on the same network.
# Independent clients: websocat (the WebSocket client; it adds the `Authorization: Bearer` header of the ops token,
# docs/spec/api.md#access, which strfry cannot send), strfry 1.1.3 in Docker (dockurr/strfry, pinned by digest), python3
# (standard library) and tests/acceptance/oracle/oracle.py for the NIP-01 id and BIP-340 signature of the relay's events.
# The ops token comes from secrets/serve_tokens. The script always stops collect on bigbrotr-staging-2 (also one that
# restarts in a loop), and starts it again at the end when it was running or restarting. Nothing is written to the
# record; no event goes to any relay. The script prints counts and
# filter line numbers only, never the bytes of an event.
# Tools: docker compose, websocat (a static binary: it is mounted into the containers), curl, jq, python3, git, gh.
set -eu
ACC_NAME=v0.9-relay
# shellcheck source=tests/acceptance/lib.sh
. tests/acceptance/lib.sh
need "docker compose" websocat curl jq python3 git gh
FILTERS=crates/serve/tests/data/filters-1000.jsonl
STRFRY=dockurr/strfry@sha256:599ab3500dbfbe6cb78c668e1892cd9802c192d066df4660e8e3175034a8344d
ROOT=/data/staging-2
STACK=$ROOT/current
WEBSOCAT=$(command -v websocat)
COMPOSE_PROJECT_NAME=bigbrotr-staging-2
export COMPOSE_PROJECT_NAME
dc() { (cd "$STACK" && docker compose "$@"); }

dir=$(mktemp -d "${TMPDIR:-/tmp}/bb-$ACC_NAME.XXXXXX")
px=bbacc-relay-$$-px
restart=
cleanup() {
  docker rm -f "$px" > /dev/null 2>&1 || true
  if [ -n "$restart" ]; then dc start collect > /dev/null 2>&1 || echo "$ACC_NAME: start collect of bigbrotr-staging-2 again by hand" >&2; fi
  rm -rf "$dir"
}
trap cleanup EXIT
trap 'exit 1' INT TERM HUP   # dash runs the EXIT trap only on exit

s=$(sha) || exit 1
git show "$s:$FILTERS" > "$dir/filters.jsonl" 2> /dev/null || : > "$dir/filters.jsonl"
test -s "$dir/filters.jsonl" \
  || acc_fail "$FILTERS does not exist in commit $s yet (lane serve): no filter set, so not passed"
[ "$(grep -c . "$dir/filters.jsonl")" = 1000 ] || acc_fail "$FILTERS does not hold 1,000 lines"
jq -e -s 'all(.[]; type == "object" and ((.limit // 100) | type == "number" and . <= 500))' "$dir/filters.jsonl" > /dev/null \
  || acc_fail "$FILTERS: a line is not one NIP-01 filter object with a limit of at most 500"
test -s "$STACK/compose.yaml" || acc_fail "no stack in $STACK (project bigbrotr-staging-2, docs/spec/deploy.md#staging)"
same_build "$STACK" serve
for r in "$ROOT"/*/RUN_START; do
  [ -f "$r" ] || continue
  [ -z "$(find "$(dirname "$r")" -type f -mmin -10 | head -n 1)" ] \
    || acc_fail "a long run uses bigbrotr-staging-2 ($(dirname "$r") was written in the last 10 minutes): this row never runs on the stack of a long run"
done
test -s "$STACK/bigbrotr.toml" || acc_fail "no $STACK/bigbrotr.toml: the levels of [collect.kinds] cannot be read"
TOKEN=$(awk '$1 == "ops" { print $2 }' "$STACK/secrets/serve_tokens" 2> /dev/null)
[ -n "$TOKEN" ] || acc_fail "no ops token in $STACK/secrets/serve_tokens"
pg "$STACK" "SELECT count(*) FROM own_events" > /dev/null || acc_fail "own_events of bigbrotr-staging-2 cannot be read"
ch "$STACK" "SELECT count() FROM bigbrotr.events WHERE 0" > /dev/null || acc_fail "bigbrotr.events of bigbrotr-staging-2 cannot be read"

# The default network of bigbrotr-staging-2, where serve listens on serve:7070, and a TCP relay to it on that network.
net=$(docker network ls -q --filter label=com.docker.compose.project=bigbrotr-staging-2 \
        --filter label=com.docker.compose.network=default | head -n 1)
[ -n "$net" ] || acc_fail "bigbrotr-staging-2 has no default network"
net=$(docker network inspect -f '{{.Name}}' "$net")
docker run -d --rm --network "$net" --name "$px" -p 127.0.0.1::7070 -v "$WEBSOCAT:/usr/local/bin/websocat:ro" \
  --entrypoint websocat "$STRFRY" -b tcp-l:0.0.0.0:7070 tcp:serve:7070 > /dev/null \
  || acc_fail "cannot start the TCP relay to serve on the network $net"
addr=$(docker port "$px" 7070 | head -n 1)
[ -n "$addr" ] || acc_fail "the TCP relay to serve has no port on 127.0.0.1"
SERVE=http://$addr
relay=ws://$addr/relay
export TOKEN SERVE
i=0
until curl -fsS -H 'Accept: application/nostr+json' -H "Authorization: Bearer $TOKEN" "$SERVE/relay" 2> /dev/null \
        | jq -e '.supported_nips | index(77)' > /dev/null; do
  i=$((i + 1))
  [ "$i" -le 10 ] || acc_fail "no archive relay with NIP-77 at ws://serve:7070/relay of bigbrotr-staging-2 (its NIP-11 supported_nips): not built or not running"
  sleep 1
done

if dc ps --status running --status restarting --services | grep -qx collect; then restart=1; fi
dc stop collect > /dev/null 2>&1 || acc_fail "cannot stop collect on bigbrotr-staging-2"

# Part 1: the relay against HTTP, filter by filter.
python3 - "$dir/filters.jsonl" "$relay" "$STACK/bigbrotr.toml" "$STACK" > "$dir/part1.txt" <<'EOF' || { cat "$dir/part1.txt" >&2; acc_fail "the relay does not return the events HTTP returns"; }
import hashlib, json, os, re, select, subprocess, sys, time, tomllib, urllib.error, urllib.request
sys.path.insert(0, "tests/acceptance/oracle")
import oracle
path, relay, toml_path, stack = sys.argv[1:5]
serve, token = os.environ["SERVE"], os.environ["TOKEN"]
FIELDS = ("id", "pubkey", "created_at", "kind", "tags", "content", "sig")
HEX64 = re.compile(r"[0-9a-f]{64}")

def sql(engine, q):
    """The rows of the script's own SQL on bigbrotr-staging-2, through lib.sh ch or pg; one list of words per row."""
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

docs = {}   # the event documents of one filter: judge() empties it (a newer version can replace an event during the run)

def doc(i):
    if i not in docs:
        s, d = http("GET", "/v1/events/" + i)
        docs[i] = d if s == 200 else None
    return docs[i]

def unservable(i):
    """None: no event document; False: servable; else the reason it is taken out."""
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
                return "HTTP item %s has no event document" % x["id"]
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

# Part 2: strfry syncs a window from the archive relay with NIP-77.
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
docker run --rm --network "$net" -v "$WEBSOCAT:/usr/local/bin/websocat:ro" -e TOKEN -e WINDOW="$window" \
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
