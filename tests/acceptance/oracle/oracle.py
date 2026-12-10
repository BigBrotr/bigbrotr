#!/usr/bin/env python3
"""The independent oracle of the held-out checks: a Nostr client and checker with no product code.

It shares no code with BigBrotr: the WebSocket client, the NIP-01 id and the BIP-340 signature check are written here
with the Python standard library only. It reads the record with its own SQL through clickhouse-client (env CH, default
the ClickHouse of the staging stack) and never through a product command. Software families come from the fixture
tests/acceptance/data/families.tsv (env FAMILIES), built once from the test corpus by gates/corpus/families.sh. It
prints counts and event ids only, never the bytes of an event; the raw events it logs stay in its own log folder.

  listen  --relays FILE --count N --seconds S --out DIR    hold a live subscription ({"limit":0}) to the first N relays
          of FILE and log (relay, id, created_at, receive time ms, kind, size) to DIR/pairs.tsv, each raw event once
          to DIR/events.jsonl, and DIR/done at the end. It reconnects after 5 s; events before EOSE are not logged.
  check-live --log DIR [--min-covered 0.9] [--min-seconds 3540]   the live oracle: the listener ran at least the
          seconds given; every logged pair that falls inside a live session of the record that covers its receive time
          (2 s margin at each end) has a sighting of method live or live_auth (0 missing, 0 found only by another
          method: a copy fetched again later by req hides a lost arrival time); every relay with a logged pair has
          sightings since the start; covered pairs are at least the share given. A missing pair whose event fails the
          id or signature check, is over 512 KiB in its canonical compact form (max_event_size), came in a message over
          513 KiB (the message limit) or has an ephemeral kind (20000-29999) is left out and counted.
  check-windows --method req|neg --relays N --families F [--run DIR] [--in-run] [--fresh S --wait S] [--bytes-per-id B]
          the history and NIP-77 oracles: for N relays with an `ok` session of the method, a paged REQ walk of a random
          sub-window (at most --hour s) of the closed part of its window (older than 1 day); every id it returns is in
          sightings of that relay (0 missing); at least F software families. neg: only sessions that ended in the last
          --fresh s (newest first, polled for up to --wait s), and every id of the record that the walk does not
          return must be explained: seen on that relay before the session started (its have side), an older version
          of a replaceable or addressable event, named by a kind 5 of its author that the relay serves, or expired
          (NIP-40). --in-run: only sessions that started since RUN_START of --run. --bytes-per-id: session bytes over
          remote_ids, summed over every ok neg session since RUN_START of --run with at least 10,000 remote_ids, at
          most B.
  refusal --samples FILE [--share 0.10] [--relays 0.05]    the refusal pass value: from per-day counts, each line
          "<unix s> <url> <day> <connection attempts> <refusals>" (copies of the relay_status day counters at v0.2, the
          checks rows from v0.3; the largest copy of a day counts), the relays with refusals above the share
          of their connection attempts on any day are at most the relay share of the relays of the run; per family.
  check-states --run DIR                                    the census part of the v0.3 run: the relay_state_log rows
          written since RUN_START by census rounds equal the health and round outcome that this file computes again
          from the `rounds` and `checks` rows (census and collect writers, `live` rows included), with the life cycle
          rule of docs/spec/census.md#health-evidence (see judge_relay for each reading of that rule).
  software                                                  for each relay URL on stdin: its software family
  self-test                                                 the id, signature, serializer and judging vectors, offline
"""
import argparse, asyncio, hashlib, json, os, random, re, shlex, ssl, struct, subprocess, sys, time, urllib.parse, urllib.request

MAX_EVENT = 512 * 1024         # max_event_size, on the canonical compact serialization (docs/spec/config.md#event-size)
MAX_MESSAGE = MAX_EVENT + 1024  # the WebSocket message limit: max_event_size + 1 KiB
CH = os.environ.get("CH", "docker compose -p bigbrotr-staging exec -T clickhouse clickhouse-client --user bigbrotr --password bigbrotr")
DB = os.environ.get("DB", "bigbrotr")
NOTHING = ("refused_auth", "refused_size", "refused_age", "violation", "inconsistent")  # statuses that cover nothing
LIVE = ("live", "live_auth")  # the methods of a live arrival
FAMILIES = os.environ.get("FAMILIES", os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "data", "families.tsv"))

# --- NIP-01 id and BIP-340 signature, from the two specifications -------------------------------------------------
ESC = {"\n": "\\n", '"': '\\"', "\\": "\\\\", "\r": "\\r", "\t": "\\t", "\b": "\\b", "\f": "\\f"}
P = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEFFFFFC2F
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798, 0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8)

def jstr(s):
    return '"' + "".join(ESC.get(c, c) for c in s) + '"'

def serial(e):
    """The NIP-01 serialization of an event, or None when a field has the wrong type."""
    try:
        if not (isinstance(e["pubkey"], str) and type(e["created_at"]) is int and type(e["kind"]) is int and isinstance(e["content"], str)):
            return None
        if not all(isinstance(t, list) and all(isinstance(x, str) for x in t) for t in e["tags"]):
            return None
        tags = ",".join("[" + ",".join(jstr(x) for x in t) + "]" for t in e["tags"])
        return "[0,%s,%d,%d,[%s],%s]" % (jstr(e["pubkey"]), e["created_at"], e["kind"], tags, jstr(e["content"]))
    except (KeyError, TypeError):
        return None

def canonical_size(e):
    """The bytes of the canonical compact event object: the id preimage plus 253 B (id, pubkey, sig and the keys)."""
    s = serial(e)
    return None if s is None else len(s.encode()) + 253

def add(p1, p2):
    if p1 is None:
        return p2
    if p2 is None:
        return p1
    if p1[0] == p2[0] and p1[1] != p2[1]:
        return None
    lam = (3 * p1[0] * p1[0] * pow(2 * p1[1], P - 2, P)) % P if p1 == p2 else ((p2[1] - p1[1]) * pow(p2[0] - p1[0], P - 2, P)) % P
    x = (lam * lam - p1[0] - p2[0]) % P
    return x, (lam * (p1[0] - x) - p1[1]) % P

def mul(pt, k):
    r = None
    while k:
        if k & 1:
            r = add(r, pt)
        pt, k = add(pt, pt), k >> 1
    return r

def tagged(tag, msg):
    t = hashlib.sha256(tag.encode()).digest()
    return hashlib.sha256(t + t + msg).digest()

def schnorr_ok(msg, pub, sig):
    if len(msg) != 32 or len(pub) != 32 or len(sig) != 64:
        return False
    x, r, s = int.from_bytes(pub, "big"), int.from_bytes(sig[:32], "big"), int.from_bytes(sig[32:], "big")
    if x >= P or r >= P or s >= N:
        return False
    y = pow((pow(x, 3, P) + 7) % P, (P + 1) // 4, P)
    if (y * y) % P != (pow(x, 3, P) + 7) % P:
        return False
    pt = (x, y if y % 2 == 0 else P - y)
    e = int.from_bytes(tagged("BIP0340/challenge", sig[:32] + pub + msg), "big") % N
    rr = add(mul(G, s), mul(pt, N - e))
    return rr is not None and rr[1] % 2 == 0 and rr[0] == r

def valid(e):
    """True when the id is the sha256 of the serialization and the signature verifies."""
    s = serial(e)
    try:
        return s is not None and hashlib.sha256(s.encode()).hexdigest() == e["id"] and \
            schnorr_ok(bytes.fromhex(e["id"]), bytes.fromhex(e["pubkey"]), bytes.fromhex(e["sig"]))
    except (KeyError, ValueError, TypeError):
        return False

# --- a minimal WebSocket client (RFC 6455) ----------------------------------------------------------------------
class Socket:
    async def open(self, url, timeout=15):
        u = urllib.parse.urlsplit(url)
        tls = u.scheme == "wss"
        port = u.port or (443 if tls else 80)
        ctx = ssl.create_default_context() if tls else None
        self.r, self.w = await asyncio.wait_for(asyncio.open_connection(u.hostname, port, ssl=ctx, server_hostname=u.hostname if tls else None), timeout)
        key = __import__("base64").b64encode(os.urandom(16)).decode()
        host = u.hostname + ("" if u.port is None else ":%d" % u.port)
        req = ("GET %s HTTP/1.1\r\nHost: %s\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: %s\r\n"
               "Sec-WebSocket-Version: 13\r\nUser-Agent: bigbrotr-acceptance-oracle\r\n\r\n") % (u.path or "/", host, key)
        self.w.write(req.encode())
        head = await asyncio.wait_for(self.r.readuntil(b"\r\n\r\n"), timeout)
        if not head.startswith(b"HTTP/1.1 101"):
            raise ConnectionError(head.split(b"\r\n")[0].decode(errors="replace"))
        return self

    def send(self, text, opcode=1):
        data = text.encode() if isinstance(text, str) else text
        mask = os.urandom(4)
        n = len(data)
        head = bytes([0x80 | opcode]) + (bytes([0x80 | n]) if n < 126 else bytes([0xFE]) + struct.pack(">H", n) if n < 65536 else bytes([0xFF]) + struct.pack(">Q", n))
        self.w.write(head + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    async def recv(self):
        """The next text message; answers pings; raises on close."""
        parts = []
        while True:
            b0, b1 = await self.r.readexactly(2)
            n = b1 & 0x7F
            n = struct.unpack(">H", await self.r.readexactly(2))[0] if n == 126 else struct.unpack(">Q", await self.r.readexactly(8))[0] if n == 127 else n
            mask = await self.r.readexactly(4) if b1 & 0x80 else None
            data = await self.r.readexactly(n)
            if mask:
                data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
            op = b0 & 0x0F
            if op == 9:
                self.send(data, 10)
            elif op == 8:
                raise ConnectionError("closed by the relay")
            elif op in (0, 1, 2):
                parts.append(data)
                if b0 & 0x80:
                    return b"".join(parts).decode(errors="replace")

    def close(self):
        try:
            self.w.close()
        except Exception:
            pass

# --- listen ------------------------------------------------------------------------------------------------------
def relays_of(path, count):
    urls = [l.strip() for l in open(path) if re.match(r"wss?://", l.strip())]
    return urls[:count]

async def listen_one(url, out, end, seen):
    pairs, events = open(os.path.join(out, "pairs.tsv"), "a"), open(os.path.join(out, "events.jsonl"), "a")
    while time.time() < end:
        sock = None
        try:
            sock = await Socket().open(url)
            sock.send(json.dumps(["REQ", "oracle", {"limit": 0}]))
            live = False
            while time.time() < end:
                raw = await asyncio.wait_for(sock.recv(), max(1, end - time.time()))
                msg = json.loads(raw)
                if msg[0] == "EOSE":
                    live = True
                elif msg[0] == "CLOSED":
                    raise ConnectionError("CLOSED")
                elif msg[0] == "EVENT" and live and len(msg) >= 3 and isinstance(msg[2], dict):
                    e, now = msg[2], int(time.time() * 1000)
                    eid = str(e.get("id", ""))
                    if not re.fullmatch(r"[0-9a-f]{64}", eid):
                        continue
                    pairs.write("%s\t%s\t%d\t%d\t%d\t%d\n" % (url, eid, int(e.get("created_at", 0)) if type(e.get("created_at")) is int else 0, now,
                                                              int(e.get("kind", -1)) if type(e.get("kind")) is int else -1, len(raw.encode())))
                    pairs.flush()
                    if eid not in seen:
                        seen.add(eid)
                        events.write(json.dumps({"event": e}) + "\n")
                        events.flush()
        except (asyncio.TimeoutError, OSError, ConnectionError, ValueError, IndexError, asyncio.IncompleteReadError, ssl.SSLError):
            pass
        finally:
            sock and sock.close()
        await asyncio.sleep(min(5, max(0, end - time.time())))

def listen(opt):
    os.makedirs(opt.out, exist_ok=True)
    for name in ("pairs.tsv", "events.jsonl", "done"):
        p = os.path.join(opt.out, name)
        os.path.exists(p) and os.remove(p)
    urls, start = relays_of(opt.relays, opt.count), int(time.time() * 1000)
    end = time.time() + opt.seconds
    async def main():
        seen = set()
        await asyncio.gather(*(listen_one(u, opt.out, end, seen) for u in urls))
    asyncio.run(main())
    with open(os.path.join(opt.out, "done"), "w") as f:
        json.dump({"start_ms": start, "end_ms": int(time.time() * 1000), "relays": urls}, f)
    n = sum(1 for _ in open(os.path.join(opt.out, "pairs.tsv"))) if os.path.exists(os.path.join(opt.out, "pairs.tsv")) else 0
    print("oracle listen: %d relays, %d pairs, %d s" % (len(urls), n, opt.seconds))

# --- SQL through clickhouse-client -------------------------------------------------------------------------------
def sql(query, external=None):
    """Rows of TabSeparated output. external: (name, structure, rows) sent on stdin as an external table."""
    cmd = shlex.split(CH) + ["--query", query, "--format", "TabSeparated"]
    data = None
    if external:
        name, structure, rows = external
        cmd += ["--external", "--file=-", "--name=" + name, "--structure=" + structure]
        data = "".join("\t".join(str(x) for x in r) + "\n" for r in rows)
    p = subprocess.run(cmd, input=data or "", capture_output=True, text=True)  # never the caller's stdin: the client would read it
    if p.returncode != 0:
        sys.exit("oracle: clickhouse-client failed: %s" % (p.stderr.strip().splitlines() or ["?"])[-1])
    return [l.split("\t") for l in p.stdout.splitlines() if l]

def quote(s):
    return "'" + s.replace("\\", "\\\\").replace("'", "\\'") + "'"

def norm(url):
    """The form both sides are compared in: lower case, no trailing slash."""
    return url.strip().lower().rstrip("/")

URL = "replaceRegexpOne(lower(url), '/+$', '')"  # norm() in SQL
RELAYS = "(SELECT id, any(%s) AS nurl FROM %s.relays GROUP BY id)" % (URL, DB)

def run_start(folder):
    """RUN_START of a run: the Unix ms that its start mode wrote into the run folder."""
    path = os.path.join(folder, "RUN_START")
    if not os.path.exists(path):
        sys.exit("oracle: no %s: run the start mode of the script when the run starts" % path)
    return int(open(path).read().split()[0])

# --- judging, pure functions (self-test) -------------------------------------------------------------------------
def live_verdict(covered, found):
    """(missing, found only by another method) of the covered pairs; found: pair -> True when a live sighting exists."""
    return sorted(k for k in covered if k not in found), sorted(k for k in covered if k in found and not found[k])

def subwindow(t_from, t_to, size, rnd):
    """A random window of at most size seconds inside [t_from, t_to], or None when that range is empty."""
    if t_to <= t_from:
        return None
    a = t_from + int(rnd.random() * max(0, t_to - t_from - size))
    return a, min(t_to, a + size)

def replaceable(kind):
    return kind in (0, 3) or 10000 <= kind < 20000 or 30000 <= kind < 40000

def superseded(versions):
    """The ids that are not the current version (NIP-01: the newest created_at, then the lowest id), from rows
    (id, kind, pubkey, created_at, d) of replaceable and addressable events."""
    best = {}
    for i, kind, pk, ca, d in versions:
        key = (kind, pk, d if 30000 <= kind < 40000 else "")
        if key not in best or (ca, -int(i, 16)) > (best[key][1], -int(best[key][0], 16)):
            best[key] = (i, ca)
    return {i for i, kind, pk, ca, d in versions if best[(kind, pk, d if 30000 <= kind < 40000 else "")][0] != i}

def deleted(deletions, targets):
    """The target ids that a valid kind 5 of the same author names. deletions: kind 5 events as dicts; targets:
    id -> (pubkey, address "kind:pubkey:d" or "")."""
    out = set()
    for e in deletions:
        if e.get("kind") != 5 or not valid(e):
            continue
        named = {t[1] for t in e.get("tags", []) if len(t) > 1 and t[0] in ("e", "a")}
        out |= {i for i, (pk, addr) in targets.items() if pk == e.get("pubkey") and (i in named or addr and addr in named)}
    return out

def family(software):
    """The family of a NIP-11 software value: the last path part, lower case, without .git."""
    name = str(software or "").strip().rstrip("/").rsplit("/", 1)[-1].lower()
    return re.sub(r"\.git$", "", name) or "unknown"

def refusal_verdict(samples, share, relays):
    """(passed, the relays over the share on some day, the relays of the run). samples: (url, day, conns, refusals);
    counters only grow within a day, so the largest copy of a day is its last."""
    last = {}
    for url, day, conns, refused in samples:
        old = last.get((url, day), (0, 0))
        last[(url, day)] = (max(old[0], conns), max(old[1], refused))
    run = {u for (u, _), (c, r) in last.items() if c or r}
    over = sorted({u for (u, _), (c, r) in last.items() if r > share * max(c, 1)})
    return len(over) <= relays * len(run) and bool(run), over, sorted(run)

# --- check-live --------------------------------------------------------------------------------------------------
def check_live(opt):
    done = os.path.join(opt.log, "done")
    if not os.path.exists(done):
        sys.exit("oracle: no finished log in %s; start it with the run:\n  python3 tests/acceptance/oracle/oracle.py listen "
                 "--relays config/tracer-relays.txt --count 4 --seconds 3600 --out %s" % (opt.log, opt.log))
    meta = json.load(open(done))
    ran = (meta["end_ms"] - meta["start_ms"]) / 1000
    rows = [l.rstrip("\n").split("\t") for l in open(os.path.join(opt.log, "pairs.tsv"))] if os.path.exists(os.path.join(opt.log, "pairs.tsv")) else []
    pairs = {}
    for url, eid, created, t, kind, size in rows:
        pairs.setdefault((norm(url), eid), (int(created), int(t), int(kind), int(size)))
    reached = sorted({u for u, _ in pairs})
    if not reached:
        sys.exit("oracle: the oracle logged no event on %d relays: the check cannot judge" % len(meta["relays"]))
    urls = ",".join(quote(norm(u)) for u in meta["relays"])
    now = int(time.time() * 1000)
    sessions = {}
    for url, started, ended, status in sql(
            "SELECT r.nurl, toUnixTimestamp64Milli(s.started), toUnixTimestamp64Milli(s.ended), toString(s.status) "
            "FROM %s.sessions AS s FINAL INNER JOIN %s AS r ON r.id = s.relay "
            "WHERE s.method = 'live' AND r.nurl IN (%s)" % (DB, RELAYS, urls)):
        if status not in NOTHING:
            sessions.setdefault(url, []).append((int(started), int(ended) if int(ended) > 0 else now))
    covered = {k for k, v in pairs.items() if any(a + 2000 <= v[1] <= b - 2000 for a, b in sessions.get(k[0], []))}
    found = {(u, i): live == "1" for u, i, live in sql(
        "SELECT p.url, p.id, toString(max(toString(s.method) IN (%s))) FROM pairs AS p INNER JOIN (SELECT r.nurl AS url, lower(hex(s.id)) AS id, "
        "s.method AS method FROM %s.sightings AS s INNER JOIN %s AS r ON r.id = s.relay WHERE s.src = 0 "
        "AND s.created_at IN (SELECT created_at FROM pairs)) AS s ON s.url = p.url AND s.id = p.id GROUP BY p.url, p.id"
        % (",".join(quote(m) for m in LIVE), DB, RELAYS),
        ("pairs", "url String, id String, created_at UInt64", [(u, i, v[0]) for (u, i), v in pairs.items()]))}
    missing, later = live_verdict(covered, found)
    events = {}
    if missing:
        want = {i for _, i in missing}
        for line in open(os.path.join(opt.log, "events.jsonl")):
            e = json.loads(line)["event"]
            if e.get("id") in want:
                events[e["id"]] = e
    left_out, real = [], []
    for u, i in missing:
        e, (_, _, kind, size) = events.get(i), pairs[(u, i)]
        (left_out if e is None or size > MAX_MESSAGE or (canonical_size(e) or 0) > MAX_EVENT or 20000 <= kind < 30000 or not valid(e)
         else real).append((u, i))
    per_relay = dict(sql("SELECT r.nurl, toString(count()) FROM %s.sightings AS s INNER JOIN %s AS r ON r.id = s.relay "
                         "WHERE r.nurl IN (%s) AND s.src = 0 AND s.first_seen >= fromUnixTimestamp64Milli(toInt64(%d)) GROUP BY r.nurl"
                         % (DB, RELAYS, urls, meta["start_ms"])))
    silent = [u for u in reached if int(per_relay.get(u, 0)) == 0]
    share = len(covered) / len(pairs)
    print("oracle live: listened %d s; %d relays reached of %d; %d pairs; %d inside a covering session (%.1f%%); %d missing; "
          "%d found only by another method; %d left out (invalid, too large or ephemeral)" % (
              ran, len(reached), len(meta["relays"]), len(pairs), len(covered), 100 * share, len(real), len(later), len(left_out)))
    for u, i in real[:20]:
        print("missing  %s  %s" % (u, i))
    for u, i in later[:20]:
        print("later    %s  %s: no live sighting inside a covering live session" % (u, i))
    for u in silent:
        print("silent   %s: the oracle logged events, the record has no sighting since the start" % u)
    ran < opt.min_seconds and print("short    the listener ran %d s, under %d s" % (ran, opt.min_seconds))
    share < opt.min_covered and print("covered  %.1f%% of the logged pairs, below %.0f%%" % (100 * share, 100 * opt.min_covered))
    sys.exit(0 if not real and not later and not silent and share >= opt.min_covered and ran >= opt.min_seconds else 1)

# --- check-windows -----------------------------------------------------------------------------------------------
async def walk(url, since, until, page=500, more=None):
    """The events of a window by paged REQ, newest first, as id -> event; None when one second holds more than a page.
    more: extra filter keys (for example the kind 5 events that name some ids)."""
    sock, got_all = await Socket().open(url), {}
    try:
        while True:
            sock.send(json.dumps(["REQ", "w", dict(more or {}, since=since, until=until, limit=page)]))
            got = []
            while True:
                msg = json.loads(await asyncio.wait_for(sock.recv(), 60))
                if msg[0] == "EVENT" and isinstance(msg[2], dict) and isinstance(msg[2].get("id"), str):
                    got.append(msg[2])
                elif msg[0] in ("EOSE", "CLOSED"):
                    break
            sock.send(json.dumps(["CLOSE", "w"]))
            new = [e for e in got if e["id"] not in got_all]
            got_all.update((e["id"], e) for e in new)
            if not new:
                return got_all
            low = min([e.get("created_at") for e in got if type(e.get("created_at")) is int] or [until])
            if low == until and len(got) >= page:
                return None
            until = low
    finally:
        sock.close()

def load_families(path):
    """url -> software family, from the families fixture: one "url<TAB>family" line per relay, # starts a comment."""
    out = {}
    with open(path, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            url, sep, fam = line.partition("\t")
            if not sep or not fam or url != norm(url):
                sys.exit("oracle: %s line %d is not \"<normalized url><TAB><family>\"" % (path, n))
            out[url] = fam
    return out

def families(urls):
    """url -> software family, from the families fixture (built once from the test corpus); "unknown" when absent."""
    urls = sorted({norm(u) for u in urls})
    if not urls:
        return {}
    found = load_families(FAMILIES)
    return {u: found.get(u, "unknown") for u in urls}

def explain(url, extra, started_ms, first_ms):
    """For the record ids of a neg session's sub-window that the walk did not return: id -> why, or "" (unexplained)."""
    why = {i: "have" for i in extra if first_ms[i] < started_ms}
    rest = sorted(set(extra) - set(why))
    if not rest:
        return why
    ids = ",".join("unhex(%s)" % quote(i) for i in rest)
    rows = sql("SELECT lower(hex(id)), toString(kind), lower(hex(pubkey)), toString(created_at), "
               "arrayFirst(t -> t[1] = 'd', tags)[2], toString(toUInt64OrZero(arrayFirst(t -> t[1] = 'expiration', tags)[2])) "
               "FROM %s.events FINAL WHERE id IN (%s)" % (DB, ids))
    meta = {i: (int(k), pk, int(ca), d, int(x)) for i, k, pk, ca, d, x in rows}
    now = int(time.time())
    why.update((i, "expired") for i, m in meta.items() if 0 < m[4] < now)
    groups = {(m[0], m[1]) for i, m in meta.items() if replaceable(m[0]) and i not in why}
    if groups:
        cond = " OR ".join("(kind = %d AND pubkey = unhex(%s))" % (k, quote(pk)) for k, pk in sorted(groups))
        versions = [(i, int(k), pk, int(ca), d) for i, k, pk, ca, d in sql(
            "SELECT lower(hex(id)), toString(kind), lower(hex(pubkey)), toString(created_at), arrayFirst(t -> t[1] = 'd', tags)[2] "
            "FROM %s.events FINAL WHERE %s" % (DB, cond))]
        why.update((i, "replaced") for i in superseded(versions) if i in meta and i not in why)
    left = [i for i in rest if i not in why and i in meta]
    if left:
        targets = {i: (meta[i][1], "%d:%s:%s" % (meta[i][0], meta[i][1], meta[i][3]) if 30000 <= meta[i][0] < 40000 else "") for i in left}
        found, addrs = {}, sorted({a for _, a in targets.values() if a})
        asks = [{"kinds": [5], "#e": left[n:n + 100]} for n in range(0, len(left), 100)]
        asks += [{"kinds": [5], "#a": addrs[n:n + 100]} for n in range(0, len(addrs), 100)]
        for more in asks:
            found.update(asyncio.run(walk(url, 0, int(time.time()), more=more)) or {})
        why.update((i, "deleted") for i in deleted(found.values(), targets))
    return {i: why.get(i, "") for i in extra}

def check_windows(opt):
    day, rnd = int(time.time()) - 86400, random.Random()
    fresh = opt.method == "neg" and opt.fresh
    deadline, checked, seen, fail = time.time() + (opt.wait if fresh else 0), [], set(), False
    since = "AND s.started >= fromUnixTimestamp64Milli(toInt64(%d))" % run_start(opt.run) if opt.in_run else ""
    while True:
        rows = sql("SELECT r.nurl, toString(s.id), toString(s.t_from), toString(s.t_to), toString(toUnixTimestamp64Milli(s.started)) "
                   "FROM %s.sessions AS s FINAL INNER JOIN %s AS r ON r.id = s.relay "
                   "WHERE toString(s.method) = %s AND toString(s.status) = 'ok' AND s.t_to > s.t_from AND s.t_from < %d %s %s "
                   "ORDER BY %s LIMIT 1 BY r.nurl" % (DB, RELAYS, quote(opt.method), day,
                   "AND s.ended >= now64(3) - INTERVAL %d SECOND" % opt.fresh if fresh else "", since, "s.ended DESC" if fresh else "rand()"))
        for url, sid, t_from, t_to, started in rows:
            if len(checked) == opt.relays or url in seen:
                continue
            seen.add(url)
            win = subwindow(int(t_from), min(int(t_to), day), opt.hour, rnd)
            try:
                got = asyncio.run(walk(url, *win))
            except Exception as error:
                print("skip     %s: the oracle walk failed (%s)" % (url, type(error).__name__))
                continue
            if got is None:
                print("skip     %s: one second holds more than a page" % url)
                continue
            first = {i: int(t) for i, t in sql(
                "SELECT lower(hex(s.id)), toString(toUnixTimestamp64Milli(min(s.first_seen))) FROM %s.sightings AS s INNER JOIN %s AS r "
                "ON r.id = s.relay WHERE r.nurl = %s AND s.created_at BETWEEN %d AND %d AND s.src = 0 GROUP BY s.id"
                % (DB, RELAYS, quote(url), win[0], win[1]))}
            missing, extra = set(got) - set(first), set(first) - set(got)
            why = explain(url, extra, int(started), first) if opt.method == "neg" else {}
            other = sorted(i for i in extra if opt.method == "neg" and not why.get(i))
            wrong = bool(missing or other)
            fail |= wrong
            checked.append(url)
            kinds = ", ".join("%s %d" % (w, sum(v == w for v in why.values())) for w in ("have", "replaced", "deleted", "expired"))
            print("%s %s session %s window %d..%d: walk %d, record %d, missing %d, extra %d%s" % (
                "FAIL " if wrong else "ok   ", url, sid, win[0], win[1], len(got), len(first), len(missing), len(extra),
                " (%s, other %d)" % (kinds, len(other)) if opt.method == "neg" else ""))
            for i in sorted(missing)[:5] + other[:5]:
                print("%s  %s  %s" % ("missing" if i in missing else "other  ", url, i))
        if len(checked) >= opt.relays or time.time() >= deadline:
            break
        time.sleep(60)
    fams = families(checked)
    known = {f for f in fams.values() if f != "unknown"}
    print("oracle %s windows: %d relays checked (want %d), families %s (want %d)" % (
        opt.method, len(checked), opt.relays, ", ".join(sorted(known)) or "none", opt.families))
    if opt.need_strfry and "strfry" not in known:
        print("no strfry relay among the checked relays")
        fail = True
    if opt.bytes_per_id:
        start = run_start(opt.run)
        (b, n), = sql("SELECT toString(sum(bytes)), toString(sum(remote_ids)) FROM %s.sessions FINAL WHERE toString(method) = 'neg' "
                      "AND toString(status) = 'ok' AND remote_ids >= 10000 AND started >= fromUnixTimestamp64Milli(toInt64(%d))" % (DB, start))
        per = int(b) / int(n) if int(n) else float("inf")
        print("bytes per remote id: %.1f over %s remote ids (want at most %.0f)" % (per, n, opt.bytes_per_id))
        fail |= per > opt.bytes_per_id
    sys.exit(1 if fail or len(checked) < opt.relays or len(known) < opt.families else 0)

# --- refusal -----------------------------------------------------------------------------------------------------
def refusal(opt):
    samples = []
    for line in open(opt.samples):
        f = line.split()
        if len(f) == 5:
            samples.append((norm(f[1]), f[2], int(f[3]), int(f[4])))
    ok, over, run = refusal_verdict(samples, opt.share, opt.relays)
    fams = families(run)
    for name in sorted(set(fams.values())):
        print("family   %-20s relays %4d, over %.0f%% on some day %d" % (
            name, sum(f == name for f in fams.values()), 100 * opt.share, sum(fams[u] == name for u in over)))
    for u in over[:50]:
        print("over     %s  [%s]" % (u, fams.get(u, "unknown")))
    print("refusal: %d of %d relays refused more than %.0f%% of their connection attempts on some day (want at most %.0f%%)" % (
        len(over), len(run), 100 * opt.share, 100 * opt.relays))
    sys.exit(0 if ok else 1)

# --- check-states: the life cycle computed again (docs/spec/census.md#health-evidence) -----------------------
ANSWERS = ("auth-required", "payment-required", "pow", "restricted", "blocked", "invalid", "unsupported", "duplicate",
           "mute", "error")  # CLOSED prefixes other than rate-limited: the relay answered NIP-01
WEEK_MS = 7 * 86400 * 1000

def connection_outcome(op, rd):
    """The outcome of one fresh connection from its open row and its read row (or None): answered, failed, refused,
    unknown, "503" (HTTP 503 without Retry-After while a socket to the host was open: limited or failed by the 7-day
    rule), "guard" (the dial guard refused: always failed), or None when the rows prove nothing (a skipped check, or
    an open that succeeded with no read row: a collect connection that is not a live one records no REQ answer)."""
    if op["status"] == "unknown":
        return "unknown"
    if op["status"] == "skip":
        return None
    if op["status"] == "fail":
        if op["reason"] == "http" and (op["http"] in (429, 403) or (op["http"] == 503 and op["retry"])):
            return "refused"
        if op["reason"] == "http" and op["http"] == 503 and op["sockets"] > 0:
            return "503"
        return "guard" if op["reason"] == "blocked-address" else "failed"
    if rd is None or rd["status"] == "skip":
        return None
    if rd["status"] == "unknown":
        return "unknown"
    if rd["status"] == "ok" or rd["auth"]:
        return "answered"
    if rd["reason"] == "rate-limited":
        return "refused"
    return "answered" if rd["reason"] in ANSWERS else "failed"

def connections(rows):
    """Fresh connections of one writer in time order: each open row with the first read row after it, before the
    next open row."""
    out = []
    for r in sorted(rows, key=lambda r: r["at"]):
        if r["type"] == "open":
            out.append([r, None])
        elif r["type"] == "read" and out and out[-1][1] is None:
            out[-1][1] = r
    return out

def judge_relay(rounds, rows, health, outcome, nfail, last_answered):
    """The (round, health, round outcome) changes of one active relay, as the census must write them.
    rounds: (round, started_ms, finished_ms, status) in time order, the judged slices; rows: its checks rows (dicts).
    The rules of docs/spec/census.md#health-evidence and #life-cycle:
    - a census connection belongs to the round its `round` column names; a collect row to the slice that holds `at`;
      a live row counts for every slice that overlaps [at, last_at];
    - every fresh connection is one round outcome, in the order of `at`; a slice with a live row and no fresh
      connection is one answered round;
    - three failed collect connections in a row are one failed round (each further three one more); an answered or
      limited round, and an unknown slice, end that run;
    - a failed or refused connection while a live row overlaps the slice is limited, unless the dial guard refused it;
    - "In a row": a failed round adds to the run toward down; an answered or limited round ends it, and so does an
      unknown round; a refused round neither adds to it nor ends it."""
    out, run = [], 0
    for rid, a, b, status in rounds:
        events = []
        if status == "unknown":
            events.append((a, "unknown"))
            run = 0
        else:
            live = any(r["type"] == "live" and r["at"] <= b and r["last_at"] >= a for r in rows)
            census = [r for r in rows if r["method"] < 128 and r["round"] == rid and r["type"] != "live"]
            collect = [r for r in rows if r["method"] >= 128 and a <= r["at"] < b and r["type"] != "live"]
            conns = [(c, False) for c in connections(census)] + [(c, True) for c in connections(collect)]
            for (op, rd), by_collect in sorted(conns, key=lambda c: c[0][0]["at"]):
                o = connection_outcome(op, rd)
                if o is None:
                    continue
                if o == "503":
                    o = "limited" if last_answered is not None and op["at"] - last_answered <= WEEK_MS else "failed"
                if o == "failed" and by_collect:
                    run += 1
                    if run % 3:
                        continue
                if o in ("failed", "refused") and live:
                    o = "limited"
                o = "failed" if o == "guard" else o
                if o in ("answered", "limited"):
                    run = 0
                if o == "answered":
                    last_answered = op["at"]
                events.append((op["at"], o))
            if not conns and live:
                events.append((a, "answered"))
                last_answered = a
        for _, o in events:
            new = health
            if o == "answered":
                new, nfail = "up", 0
            elif o == "failed":
                nfail = 1 if health in ("up", "unknown") else nfail + 1
                new = "flaky" if health in ("up", "unknown") else "down" if nfail >= 3 else health
            elif o in ("limited", "unknown"):
                nfail = 0
            if (new, o) != (health, outcome):
                out.append((rid, new, o))
            health, outcome = new, o
    return out

def check_states(opt):
    start = run_start(opt.run)
    rounds = [(int(r), int(a), int(b), st) for r, a, b, st in sql(
        "SELECT round, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(finished), toString(status) FROM %s.rounds "
        "WHERE started >= fromUnixTimestamp64Milli(toInt64(%d)) AND finished > started ORDER BY started" % (DB, start))]
    if not rounds:
        sys.exit("oracle: no finished census round since RUN_START: the census part of the run cannot be judged")
    log = {}
    for relay, at, f, t, h, o, rid in sql(
            "SELECT relay, toUnixTimestamp64Milli(at), toString(from_state), toString(to_state), toString(health), "
            "toString(round_outcome), round FROM %s.relay_state_log ORDER BY relay, at" % DB):
        log.setdefault(int(relay), []).append((int(at), f, t, h, o, int(rid)))
    rows = {}
    for f in sql("SELECT relay, toString(type), toUnixTimestamp64Milli(at), round, method, toString(status), toString(reason), "
                 "ifNull(http_status, 0), ifNull(retry_after, ''), host_sockets, auth_challenge, "
                 "ifNull(toUnixTimestamp64Milli(last_at), toUnixTimestamp64Milli(at)) FROM %s.checks "
                 "WHERE type IN ('open', 'read', 'live') AND relay != 0 AND at >= fromUnixTimestamp64Milli(toInt64(%d)) - 600000"
                 % (DB, start)):
        rows.setdefault(int(f[0]), []).append({"type": f[1], "at": int(f[2]), "round": int(f[3]), "method": int(f[4]),
            "status": f[5], "reason": f[6], "http": int(f[7]), "retry": f[8] != "", "sockets": int(f[9]),
            "auth": f[10] == "1", "last_at": int(f[11])})
    judged, skipped, bad = 0, 0, []
    for relay, entries in sorted(log.items()):
        before = [e for e in entries if e[0] < start]
        during = [e for e in entries if e[0] >= start]
        if not before or before[-1][2] != "active" or any(e[5] == 0 or e[1] != e[2] or e[2] != "active" for e in during):
            skipped += 1   # not active at RUN_START, or a state change during the run (validation, a user transition)
            continue
        h, o = before[-1][3], before[-1][4]
        answered = [e[0] for e in before if e[4] == "answered"]
        last = start if o == "answered" else (answered[-1] if answered else None)
        want = [(e[5], e[3], e[4]) for e in during if e[5] != 0]
        tries = [judge_relay(rounds, rows.get(relay, []), h, o, n, last) for n in ((1, 2) if h == "flaky" else (0,))]
        judged += 1
        if want not in tries:
            bad.append((relay, want, tries[0]))
    print("oracle states: %d census rounds since RUN_START (%d unknown); %d active relays judged, %d left out (not active at "
          "RUN_START or a state change in the run); %d differ" % (len(rounds), sum(r[3] == "unknown" for r in rounds), judged, skipped, len(bad)))
    for relay, want, got in bad[:20]:
        print("differ   relay %d: relay_state_log %s · computed %s" % (relay, want[:6], got[:6]))
    sys.exit(0 if judged and not bad else 1)

# --- self-test ---------------------------------------------------------------------------------------------------
def self_test():
    # BIP-340 test vector 0 (bips/bip-0340/test-vectors.csv): secret key 3, message zero.
    pub = bytes.fromhex("F9308A019258C31049344F85F89D5229B531C845836F99B08601F113BCE036F9")
    sig = bytes.fromhex("E907831F80848D1069A5371B402410364BDF1C5F8307B0084C55F1CE2DCA821525F66A4A85EA8B71E482A74F382D2CE5EBEEE8FDB2172F477DF4900D310536C0")
    assert schnorr_ok(bytes(32), pub, sig), "vector 0 verifies"
    assert not schnorr_ok(bytes(32), pub, sig[:63] + bytes([sig[63] ^ 1])), "a flipped bit fails"
    # Vector 1 (secret key B7E1...): message 243F6A88...
    pub1 = bytes.fromhex("DFF1D77F2A671C5F36183726DB2341BE58FEAE1DA2DECED843240F7B502BA659")
    msg1 = bytes.fromhex("243F6A8885A308D313198A2E03707344A4093822299F31D0082EFA98EC4E6C89")
    sig1 = bytes.fromhex("6896BD60EEAE296DB48A229FF71DFE071BDE413E6D43F917DC8DCF8C78DE33418906D11AC976ABCCB20B091292BFF4EA897EFCB639EA871CFA95F6DE339E4B0A")
    assert schnorr_ok(msg1, pub1, sig1) and not schnorr_ok(msg1, pub, sig1)
    e = {"pubkey": "aa", "created_at": 1, "kind": 1, "tags": [["t", "a\"b"]], "content": "x\ny \u0001"}
    assert serial(e) == '[0,"aa",1,1,[["t","a\\"b"]],"x\\ny \u0001"]', serial(e)
    assert serial(dict(e, created_at=1.0)) is None and serial(dict(e, tags=[["t", 1]])) is None
    assert not valid(dict(e, id="00" * 32, sig="00" * 64)), "a wrong id is not valid"
    full = {"id": "cd" * 32, "pubkey": "ab" * 32, "created_at": 1700000000, "kind": 1, "tags": [["t", "x"]], "content": "hi é", "sig": "ef" * 64}
    assert canonical_size(full) == len(json.dumps(full, separators=(",", ":"), ensure_ascii=False).encode()), canonical_size(full)
    # check-live: a covered pair with only a req sighting is not found live.
    a, b, c = ("r", "1"), ("r", "2"), ("r", "3")
    assert live_verdict({a, b, c}, {a: True, b: False}) == ([c], [b]), "missing c; b found only by another method"
    # check-windows: a sub-window of at most 1 h inside the range; an empty range gives none.
    rnd = random.Random(7)
    for _ in range(50):
        lo, hi = subwindow(1000, 100000, 3600, rnd)
        assert 1000 <= lo < hi <= 100000 and hi - lo <= 3600, (lo, hi)
    assert subwindow(10, 500, 3600, rnd) == (10, 500) and subwindow(5, 5, 3600, rnd) is None
    # Older versions: the newest created_at wins, then the lowest id; addressable by d; a plain kind is never replaced.
    v = [("0b", 0, "p", 10, ""), ("0a", 0, "p", 20, ""), ("09", 0, "p", 20, ""), ("0c", 30023, "p", 5, "x"), ("0d", 30023, "p", 9, "y"),
         ("0e", 30023, "p", 7, "x")]
    assert superseded(v) == {"0b", "0a", "0c"}, superseded(v)
    assert replaceable(10002) and replaceable(30078) and not replaceable(1) and not replaceable(20001)
    # Deletions: only a valid kind 5 of the same author counts; a forged one does not.
    assert deleted([dict(e, kind=5, id="00" * 32, sig="00" * 64, tags=[["e", "0f"]])], {"0f": ("aa", "")}) == set(), "invalid kind 5"
    assert family("git+https://github.com/hoytech/strfry.git") == "strfry" and family("https://github.com/fiatjaf/khatru/") == "khatru"
    assert family("") == "unknown"
    fams = load_families(FAMILIES)  # the fixture parses: normalized URLs, one family each
    assert len(fams) > 1000 and "strfry" in fams.values(), len(fams)
    assert families(["WSS://Relay.Not-In-The-Fixture.example/"]) == {"wss://relay.not-in-the-fixture.example": "unknown"}
    # Refusal: per relay and day, the last copy; relays over 10% on any day at most 5% of the relays of the run.
    s = [("u%d" % n, "d1", 100, 0) for n in range(40)] + [("u0", "d1", 50, 3), ("u1", "d2", 10, 2), ("u1", "d2", 20, 2)]
    ok, over, run = refusal_verdict(s, 0.10, 0.05)
    assert ok and over == [] and len(run) == 40, (over, run)
    ok, over, _ = refusal_verdict(s + [("u2", "d3", 10, 3), ("u3", "d3", 0, 1), ("u4", "d3", 9, 1)], 0.10, 0.05)
    assert not ok and over == ["u2", "u3", "u4"], over
    # The life cycle: rounds of 5 min; a census check in round 2; collect rows; a live row in round 4.
    rds = [(1, 0, 300000, "ok"), (2, 300000, 600000, "ok"), (3, 600000, 900000, "unknown"), (4, 900000, 1200000, "ok"),
           (5, 1200000, 1500000, "ok")]
    def row(t, at, rnd=0, method=128, status="ok", reason="", http=0, retry=False, sockets=0, auth=False, last=None):
        return {"type": t, "at": at, "round": rnd, "method": method, "status": status, "reason": reason, "http": http,
                "retry": retry, "sockets": sockets, "auth": auth, "last_at": at if last is None else last}
    fail3 = [row("open", 10000 * i, status="fail", reason="timeout") for i in (1, 2, 3)]
    assert judge_relay(rds[:1], fail3, "up", "answered", 0, None) == [(1, "flaky", "failed")], "3 collect failures are one round"
    assert judge_relay(rds[:1], fail3[:2], "up", "answered", 0, None) == [], "2 collect failures are no round"
    census = [row("open", 310000, 2, 1), row("read", 310500, 2, 1, status="fail", reason="auth-required")]
    assert judge_relay(rds[:2], fail3 + census, "up", "answered", 0, None) == [(1, "flaky", "failed"), (2, "up", "answered")]
    unknown = [row("open", 610000 + 1000 * i, status="fail", reason="timeout") for i in range(9)]
    assert judge_relay(rds[2:3], unknown, "up", "answered", 0, None) == [(3, "up", "unknown")], "an unknown slice judges nothing"
    refused = [row("open", 910000, 4, 1, status="fail", reason="http", http=429)]
    assert judge_relay(rds[3:4], refused, "up", "answered", 0, None) == [(4, "up", "refused")], "a refusal moves no health"
    live = [row("live", 1000000, last=1100000)]
    assert judge_relay(rds[3:4], refused + live, "up", "answered", 0, None) == [(4, "up", "limited")], "a live row makes it limited"
    assert judge_relay(rds[3:4], live, "flaky", "failed", 1, None) == [(4, "up", "answered")], "a live slice is answered"
    downs = [row("open", 1210000 + 1000 * i, status="fail", reason="port-closed") for i in range(6)]
    assert judge_relay(rds[4:5], downs, "flaky", "failed", 1, None) == [(5, "down", "failed")], "flaky to down at 3 rounds"
    b503 = [row("open", 1210000, 5, 1, status="fail", reason="http", http=503, sockets=2)]
    assert judge_relay(rds[4:5], b503, "up", "answered", 0, 1000000) == [(5, "up", "limited")], "503 with a socket: limited"
    assert judge_relay(rds[4:5], b503, "up", "answered", 0, None) == [(5, "flaky", "failed")], "503 after 7 days: failed"
    # In a row (docs/spec/census.md#life-cycle): a limited round ends the run toward down, a refused round does not.
    r3 = rds[3:5] + [(6, 1500000, 1800000, "ok")]
    c = lambda at, rnd, **k: row("open", at, rnd, 1, status="fail", **k)
    lim = [c(910000, 4, reason="timeout"), c(1210000, 5, reason="timeout"), row("live", 1250000, last=1260000),
           c(1510000, 6, reason="timeout")]
    assert judge_relay(r3, lim, "flaky", "failed", 1, None) == [(5, "flaky", "limited"), (6, "flaky", "failed")], \
        "a limited round ends the run: no down"
    ref = [c(910000, 4, reason="timeout"), c(1210000, 5, reason="http", http=429), c(1510000, 6, reason="timeout")]
    assert judge_relay(r3, ref, "flaky", "failed", 1, None) == [(5, "flaky", "refused"), (6, "down", "failed")], \
        "a refused round leaves the run"
    print("oracle self-test ok")

def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="what", required=True)
    a = sub.add_parser("listen")
    a.add_argument("--relays", default="config/tracer-relays.txt"); a.add_argument("--count", type=int, default=4)
    a.add_argument("--seconds", type=int, default=3600); a.add_argument("--out", required=True)
    a = sub.add_parser("check-live")
    a.add_argument("--log", required=True); a.add_argument("--min-covered", type=float, default=0.9)
    a.add_argument("--min-seconds", type=int, default=3540)
    a = sub.add_parser("check-windows")
    a.add_argument("--method", choices=("req", "neg"), required=True); a.add_argument("--relays", type=int, default=20)
    a.add_argument("--families", type=int, default=5); a.add_argument("--hour", type=int, default=3600)
    a.add_argument("--fresh", type=int, default=900); a.add_argument("--wait", type=int, default=3600)
    a.add_argument("--run", default=os.environ.get("RUN_LOG", "/work/staging/run-v0.2")); a.add_argument("--in-run", action="store_true")
    a.add_argument("--bytes-per-id", type=float, default=0); a.add_argument("--need-strfry", action="store_true")
    a = sub.add_parser("refusal")
    a.add_argument("--samples", required=True); a.add_argument("--share", type=float, default=0.10)
    a.add_argument("--relays", type=float, default=0.05)
    a = sub.add_parser("check-states")
    a.add_argument("--run", default=os.environ.get("RUN_LOG", "/work/staging/run-v0.3"))
    sub.add_parser("software")
    sub.add_parser("self-test")
    opt = ap.parse_args()
    def software(_):
        urls = [u.strip() for u in sys.stdin if u.strip()]
        fams = families(urls)
        print("\n".join("%s  %s" % (u, fams[norm(u)]) for u in urls))
    {"listen": listen, "check-live": check_live, "check-windows": check_windows, "refusal": refusal, "check-states": check_states,
     "software": software,
     "self-test": lambda _: self_test()}[opt.what](opt)

if __name__ == "__main__":
    main()
