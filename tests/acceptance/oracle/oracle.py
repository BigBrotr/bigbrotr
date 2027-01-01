#!/usr/bin/env python3
"""The independent oracle of the acceptance checks: a Nostr client and checker with no product code.

It shares no code with BigBrotr: the WebSocket client, the NIP-01 id and the BIP-340 signature check are written here
with the Python standard library only. It reads the record with its own SQL through clickhouse-client (env CH; default:
the ClickHouse of the staging stack in its install folder STAGING, default /data/staging/current when that holds a
compose.yaml, else /data/staging, as the user admin with the password of STAGING/secrets/ch_admin, as an operator does)
and never through a product command. Software families come from the fixture tests/acceptance/data/families.tsv (env
FAMILIES), built once from the test corpus by gates/corpus/families.sh. It
prints counts and event ids only, never the bytes of an event; the raw events it logs stay in its own log folder.
A log or a run of any length is judged in the same memory: a log one relay and one hour at a time, after sort(1) has put
it in order on disk; the states of a run one relay at a time.

  listen  --relays FILE --count N --seconds S --out DIR    open two independent sockets (two connections, each with its
          own live subscription {"limit":0}) to each of the first N relays of FILE and log (relay, id, created_at,
          receive time ms, kind, size, socket 0 or 1) to DIR/pairs.tsv, each raw event to DIR/events.jsonl (once in an hour), each
          open, live (EOSE), down (with the reason) and end of a socket with its time to DIR/sockets.tsv (a down also
          to stdout), and DIR/done at the end. A socket reconnects after 5 s; events before its EOSE are not logged.
  agreement --log DIR                                       per relay, from the log alone (information, no pass
          value): pairs, judged and their share, relay diverged (and how many came while the other socket was down),
          the lowest minutes, the median and p99 of the receive time difference of the two sockets, the reconnects.
  check-live --log DIR [--min-covered 0.9] [--min-relays 1] [--min-seconds 3540]
                                                                  the live oracle (docs/spec/code.md "The oracles",
          Live). The receive time of a socket is the first time it logged the id. A pair (relay, id) is judged only
          when both sockets got it at most 2 s apart; its time is the earlier receive time. A pair that one socket did
          not get, or got more than 2 s after the other, is "relay diverged": counted and printed per relay, never
          missing, never found, not in the covered share. Pass: the listener ran at least the seconds given; every
          judged pair whose time falls inside a live session of the record that covers it (2 s margin at each end)
          has a sighting of method live or live_auth (0 missing, 0 found only by another method: a copy fetched again
          later by req hides a lost arrival time); every relay reached (at least one judged pair) has sightings since
          the start; covered pairs are at least the share given of the judged pairs; with no judged pair the check
          cannot judge and fails. A missing pair whose event fails the id or signature check, is over 512 KiB in its
          canonical compact form (max_event_size), came in a message over 513 KiB (the message limit) or has an
          ephemeral kind (20000-29999) is left out and counted.
  check-windows --method req|neg --relays N --families F [--run DIR] [--in-run] [--fresh S --wait S] [--bytes-per-id B]
          the history and NIP-77 oracles: for N relays with an `ok` session of the method, a paged REQ walk of a random
          sub-window (at most --hour s) of the closed part of its window (older than 1 day); every id it returns is in
          sightings of that relay (0 missing); at least F software families. neg: only sessions that ended in the last
          --fresh s (newest first, polled for up to --wait s); a session with `missing` above 100 is not taken, and
          an id of the walk that is in the `unserved` of the session is counted apart, not as missing (the relay
          announced it and did not serve it: docs/spec/collect.md#nip77); and every id of the record that the walk
          does not return must be explained: seen on that relay before the session started (its have side), an older
          version of a replaceable or addressable event, named by a kind 5 of its author that the relay serves, or
          expired (NIP-40). --in-run: only sessions that started since RUN_START of --run. --bytes-per-id: session
          bytes over remote_ids, summed over every ok neg session since RUN_START of --run with at least 10,000
          remote_ids, at most B.
  refusal --samples FILE [--share 0.10] [--relays 0.05]    the refusal pass value: from per-day counts, each line
          "<unix s> <url> <day> <connection attempts> <refusals>" (the checks rows, from v0.3; the largest copy of a
          day counts), the relays with refusals above the share
          of their connection attempts on any day are at most the relay share of the relays of the run; per family.
  check-states --run DIR                                    the census part of the v0.3 run: the relay_state_log rows
          (PostgreSQL, the authority; PG replaces its psql command) of the census rounds that start in
          [RUN_START, RUN_END) equal the state, health, round outcome and dormant reason that this file computes again
          from the `rounds` and `checks` rows (census and collect writers, `live` rows included), with the rules of
          docs/spec/census.md#life-cycle and #health-evidence: health changes, down-7d, refused-30d and the return of
          a dormant relay included (see judge_relay for each reading of the rules). A row with no round (round 0: a
          transition of the user, a validation, an alias test; the closed list of docs/spec/data.md#relays) is taken
          as given, its state and health, and the rounds between and after such rows are computed again (judge_log);
          a row with no round and any other reason (or a round outcome) is a difference, and so is a row of the run
          whose round id is in no finished round. A relay with `checks` rows
          in [RUN_START, RUN_END) and no relay_state_log row at all (not `alias` or `blocked` in the registry: those
          are never judged by a round) is judged as a new relay (active, health unknown, no outcome) that wrote no
          row, so each row the rules make it write is a difference. It prints the relays and rounds judged.
  software                                                  for each relay URL on stdin: its software family
  self-test                                                 the id, signature, serializer and judging vectors, offline
"""
import argparse, asyncio, base64, collections, contextlib, hashlib, io, itertools, json, math, os, random, re, shlex, ssl, struct, subprocess
import sys, tempfile, time, tracemalloc, urllib.parse, urllib.request

MAX_EVENT = 512 * 1024         # max_event_size, on the canonical compact serialization (docs/spec/config.md#event-size)
MAX_MESSAGE = MAX_EVENT + 1024  # the WebSocket message limit: max_event_size + 1 KiB
STAGING = os.environ.get("STAGING") or \
    ("/data/staging/current" if os.path.exists("/data/staging/current/compose.yaml") else "/data/staging")
CH = os.environ.get("CH", "docker compose exec -T -e CLICKHOUSE_PASSWORD clickhouse clickhouse-client --user admin")
PG = os.environ.get("PG", "docker compose exec -T postgres psql -U bigbrotr -d bigbrotr -At -F '\t' -v ON_ERROR_STOP=1")
DB = os.environ.get("DB", "bigbrotr")
NOTHING = ("refused_auth", "refused_size", "refused_age", "violation", "inconsistent")  # statuses that cover nothing
LIVE = ("live", "live_auth")  # the methods of a live arrival
UNSERVED_MAX = 100  # a neg session lists its first 100 unserved ids; above that, `unserved` does not hold them all (docs/spec/data.md#sessions)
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
SOCKETS = 2       # independent sockets per relay: a pair is judged only when both got it
AGREE_MS = 2000   # the most the two receive times of one judged pair may differ; also the session margin

def relays_of(path, count):
    urls = [l.strip() for l in open(path) if re.match(r"wss?://", l.strip())]
    return urls[:count]

def ms():
    return int(time.time() * 1000)

def clean(text):
    return re.sub(r"\s+", " ", str(text))[:120]

HOUR_MS = 3600000

def new_ids():
    """new(id, ms): the id was not asked for in this hour of the clock or in the one before. It holds the ids of two hours."""
    hours = {}
    def new(eid, now):
        h = now // HOUR_MS
        for old in [x for x in hours if x < h - 1]:
            del hours[old]
        known = any(eid in ids for ids in hours.values())
        hours.setdefault(h, set()).add(eid)
        return not known
    return new

async def listen_one(url, n, out, end, new):
    """Socket n of relay url: one connection, one live subscription; it reconnects after 5 s until end. Each change
    of the socket goes to DIR/sockets.tsv: open (connected, REQ sent), live (EOSE: from here it logs pairs), down
    (the socket failed or closed, with the reason) and end."""
    pairs, events = open(os.path.join(out, "pairs.tsv"), "a"), open(os.path.join(out, "events.jsonl"), "a")
    log = open(os.path.join(out, "sockets.tsv"), "a")
    def mark(what, why=""):
        t = ms()
        log.write("%s\t%d\t%s\t%d\t%s\n" % (url, n, what, t, clean(why)))
        log.flush()
        if what == "down":
            print("oracle   %s socket %d down at %s: %s" % (url, n, utc(t), clean(why)), flush=True)
    while time.time() < end:
        sock, why = None, ""
        try:
            sock = await Socket().open(url)
            sock.send(json.dumps(["REQ", "oracle", {"limit": 0}]))
            mark("open")
            live = False
            while time.time() < end:
                raw = await asyncio.wait_for(sock.recv(), max(1, end - time.time()))
                now = ms()
                msg = json.loads(raw)
                if not isinstance(msg, list) or not msg:
                    continue
                if msg[0] == "EOSE" and not live:
                    live = True
                    mark("live")
                elif msg[0] == "CLOSED":
                    raise ConnectionError("CLOSED %s" % msg[2:3])
                elif msg[0] == "EVENT" and live and len(msg) >= 3 and isinstance(msg[2], dict):
                    e = msg[2]
                    eid = str(e.get("id", ""))
                    if not re.fullmatch(r"[0-9a-f]{64}", eid):
                        continue
                    pairs.write("%s\t%s\t%d\t%d\t%d\t%d\t%d\n" % (url, eid, int(e.get("created_at", 0)) if type(e.get("created_at")) is int else 0, now,
                                                                  int(e.get("kind", -1)) if type(e.get("kind")) is int else -1, len(raw.encode()), n))
                    pairs.flush()
                    if new(eid, now):
                        events.write(json.dumps({"event": e}) + "\n")
                        events.flush()
        except Exception as error:   # any failure of one socket: log it and reconnect
            why = "%s %s" % (type(error).__name__, error)
        finally:
            sock and sock.close()
        mark("end" if time.time() >= end else "down", why)
        await asyncio.sleep(min(5, max(0, end - time.time())))

def listen(opt):
    os.makedirs(opt.out, exist_ok=True)
    for name in ("pairs.tsv", "events.jsonl", "sockets.tsv", "done"):
        p = os.path.join(opt.out, name)
        os.path.exists(p) and os.remove(p)
    urls, start = relays_of(opt.relays, opt.count), ms()
    end = time.time() + opt.seconds
    async def main():
        new = new_ids()
        await asyncio.gather(*(listen_one(u, n, opt.out, end, new) for u in urls for n in range(SOCKETS)))
    asyncio.run(main())
    with open(os.path.join(opt.out, "done"), "w") as f:
        json.dump({"start_ms": start, "end_ms": ms(), "relays": urls, "sockets": SOCKETS}, f)
    n = sum(1 for _ in open(os.path.join(opt.out, "pairs.tsv"))) if os.path.exists(os.path.join(opt.out, "pairs.tsv")) else 0
    print("oracle listen: %d relays, %d sockets each, %d pair lines, %d s" % (len(urls), SOCKETS, n, opt.seconds))

# --- SQL through clickhouse-client -------------------------------------------------------------------------------
def rows_of(cmd, what, data="", **how):
    """The rows of a database client, one at a time: tab-separated, no empty line. Never the caller's stdin: the client
    would read it."""
    with tempfile.TemporaryFile("w+") as given, tempfile.TemporaryFile("w+") as errors:
        given.write(data)
        given.seek(0)
        with subprocess.Popen(cmd, stdin=given, stdout=subprocess.PIPE, stderr=errors, text=True, **how) as p:
            for line in p.stdout:
                if line != "\n":
                    yield line.rstrip("\n").split("\t")
        if p.returncode != 0:
            errors.seek(0)
            sys.exit("oracle: %s failed: %s" % (what, (errors.read().strip().splitlines() or ["?"])[-1]))

def sql_rows(query, external=None):
    """The rows of a ClickHouse query, one at a time. external: (name, structure, rows) sent on stdin as an external table."""
    cmd = shlex.split(CH) + ["--query", query, "--format", "TabSeparated"]
    data = ""
    if external:
        name, structure, rows = external
        cmd += ["--external", "--file=-", "--name=" + name, "--structure=" + structure]
        data = "".join("\t".join(str(x) for x in r) + "\n" for r in rows)
    env, cwd = None, None
    if "CH" not in os.environ:   # the staging stack: its folder, and the admin password from its secrets/ch_admin
        try:
            env = dict(os.environ, CLICKHOUSE_PASSWORD=open(os.path.join(STAGING, "secrets", "ch_admin")).read().rstrip("\n"))
        except OSError as e:
            sys.exit("oracle: no staging stack in %s (%s): set STAGING or CH" % (STAGING, e.strerror))
        cwd = STAGING
    return rows_of(cmd, "clickhouse-client", data, env=env, cwd=cwd)

def sql(query, external=None):
    return list(sql_rows(query, external))

def pgsql_rows(query):
    """The rows of the PostgreSQL of the staging stack (its folder), one at a time; PG replaces the command."""
    return rows_of(shlex.split(PG) + ["-c", query], "psql", cwd=None if "PG" in os.environ else STAGING)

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

def run_end(folder):
    """RUN_END of a run: the Unix ms that its start mode wrote when the run ended."""
    path = os.path.join(folder, "RUN_END")
    if not os.path.exists(path) or not open(path).read().split():
        sys.exit("oracle: no %s: the run did not finish" % path)
    return int(open(path).read().split()[0])

# --- judging, pure functions (self-test) -------------------------------------------------------------------------
def utc(t_ms):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t_ms / 1000)) + ".%03dZ" % (t_ms % 1000)

def in_order(lines, folder, *keys):
    """The tab-separated lines in the order of the keys (as sort(1) names them), lines with equal keys as they came. sort
    holds at most 64 MB of them, and the rest in files of the folder."""
    cmd = ["sort", "-s", "-S", "64M", "-T", folder, "-t", "\t"] + ["-k" + k for k in keys]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=dict(os.environ, LC_ALL="C")) as p:
        with p.stdin:
            p.stdin.writelines(lines)
        yield from p.stdout
    if p.returncode != 0:
        sys.exit("oracle: sort failed in %s" % folder)

def load_log(folder):
    """The sockets of the log of `listen`: (done, spans, downs). spans: (url, socket) -> the [live, down] intervals of that
    socket (from its EOSE to its drop, or to the end of the log); downs: url -> [socket, down ms, back live ms or None,
    reason] for each drop before the end. url is in norm() form."""
    done = json.load(open(os.path.join(folder, "done")))
    if done.get("sockets") != SOCKETS or not os.path.exists(os.path.join(folder, "sockets.tsv")):
        sys.exit("oracle: %s is not a log of the %d-socket listener (no sockets.tsv): listen again" % (folder, SOCKETS))
    spans, downs, up, waiting = {}, {}, {}, {}
    for line in open(os.path.join(folder, "sockets.tsv")):
        url, n, what, t, why = line.rstrip("\n").split("\t")
        k, t = (norm(url), int(n)), int(t)
        if what == "live":
            up[k] = t
            for d in waiting.pop(k, []):
                d[2] = t
        elif what in ("down", "end"):
            if k in up:
                spans.setdefault(k, []).append((up.pop(k), t))
            if what == "down":
                d = [k[1], t, None, why]
                downs.setdefault(k[0], []).append(d)
                waiting.setdefault(k, []).append(d)
    for k, a in up.items():
        spans.setdefault(k, []).append((a, done["end_ms"]))
    return done, spans, downs

Pair = collections.namedtuple("Pair", "url id time created kind size agreed diff sockets")

def agreement(rows, agree=AGREE_MS):
    """The pairs (url, id) of the two-socket log, from its rows (url, id, created_at, receive ms, kind, size, socket) in the
    order of url, id and receive time. The receive time of a socket is the first time it logged the id; the time of the
    pair is the earlier of the two. agreed (judged): both sockets got it, at most `agree` apart. Else "relay diverged"
    (not judged): one socket did not get it (diff None), or got it more than `agree` after the other. sockets: those
    that got it."""
    for (url, eid), got in itertools.groupby(rows, key=lambda r: r[:2]):
        first = {}
        for _, _, created, t, kind, size, n in got:
            first.setdefault(n, (t, created, kind, size))
        t, created, kind, size = next(iter(first.values()))
        diff = max(v[0] for v in first.values()) - t if len(first) == SOCKETS else None
        yield Pair(url, eid, t, created, kind, size, diff is not None and diff <= agree, diff, tuple(first))

def pairs_of(folder):
    """Each pair of the log in `folder`, by relay and then by time."""
    path = os.path.join(folder, "pairs.tsv")
    def logged():
        for line in open(path) if os.path.exists(path) else []:
            url, rest = line.split("\t", 1)
            yield norm(url) + "\t" + rest
    def rows():
        for line in in_order(logged(), folder, "1,1", "2,2", "4,4n"):
            url, eid, created, t, kind, size, n = line.split("\t")
            yield url, eid, int(created), int(t), int(kind), int(size), int(n)
    lines = (json.dumps(p.sockets) + "\t%s\t%s\t%d\t%d\t%d\t%d\t%d\t%s\n" % (p.url, p.id, p.time, p.created, p.kind, p.size, p.agreed,
                                                                        "" if p.diff is None else p.diff) for p in agreement(rows()))
    for line in in_order(lines, folder, "2,2", "4,4n"):
        sockets, url, eid, t, created, kind, size, agreed, diff = line.rstrip("\n").split("\t")
        yield Pair(url, eid, int(t), int(created), int(kind), int(size), agreed == "1", int(diff) if diff else None, tuple(json.loads(sockets)))

def quantile(counts, q):
    """The nearest-rank quantile of the values counted in a Counter, or None when it is empty."""
    left = max(1, math.ceil(q * sum(counts.values())))
    for v in sorted(counts):
        left -= counts[v]
        if left <= 0:
            return v

def rounded(diff):
    """A time difference in ms as the report counts it: to the second above a minute, to the minute above an hour. So
    the values that it counts are few, however long the log is."""
    unit = 1 if diff < 60000 else 1000 if diff < HOUR_MS else 60000
    return diff // unit * unit

def judge_live(pairs, spans, sessions=lambda url: [], found=lambda covered: {}, lost=lambda pair: None, margin=AGREE_MS):
    """The live check (docs/spec/code.md "The oracles", Live), one relay and one hour of its pairs at a time. A judged pair
    whose time lies inside a live session of the relay (sessions(url)), `margin` in from each end, is covered, and needs a
    sighting (found(covered): (url, id) -> True when a live one exists): `lost` gets each one with none, `later` counts
    those found only by another method. Returns judged, covered, later, the first 20 of them, and per relay the report,
    information with no pass value: pairs, agreed, relay diverged and, of them, those that one socket got while the other
    was down or not yet live (an oracle reconnect), covered, the time difference of the two sockets, and the five minutes
    with the lowest agreed share."""
    res = {"judged": 0, "covered": 0, "later": 0, "first": [], "relays": {}}
    for url, of_relay in itertools.groupby(pairs, key=lambda p: p.url):
        r = res["relays"][url] = {"pairs": 0, "agreed": 0, "diverged": 0, "down": 0, "covered": 0, "diffs": collections.Counter(), "low": []}
        live = sessions(url)
        for hour, batch in itertools.groupby(of_relay, key=lambda p: p.time // HOUR_MS):
            batch, near = list(batch), lambda s: s[0] <= (hour + 1) * HOUR_MS and s[1] >= hour * HOUR_MS
            here = [s for s in live if near(s)]
            covered = [p for p in batch if p.agreed and any(a + margin <= p.time <= b - margin for a, b in here)]
            seen = found(covered) if covered else {}
            for p in covered:
                if (p.url, p.id) not in seen:
                    lost(p)
                elif not seen[(p.url, p.id)]:
                    res["later"] += 1
                    len(res["first"]) < 20 and res["first"].append(p)
            up = [[s for s in spans.get((url, n), []) if near(s)] for n in range(SOCKETS)]
            for p in batch:
                if p.diff is None:
                    r["down"] += not all(any(a <= p.time <= b for a, b in up[n]) for n in range(SOCKETS) if n not in p.sockets)
                else:
                    r["diffs"][rounded(p.diff)] += 1
            for minute, of_minute in itertools.groupby(batch, key=lambda p: p.time // 60000):
                of_minute = [p.agreed for p in of_minute]
                if not all(of_minute):
                    r["low"] = sorted(r["low"] + [(sum(of_minute) / len(of_minute), minute * 60000)])[:5]
            r["pairs"] += len(batch)
            r["agreed"] += sum(p.agreed for p in batch)
            r["covered"] += len(covered)
        r["diverged"] = r["pairs"] - r["agreed"]
        res["judged"] += r["agreed"]
        res["covered"] += r["covered"]
    return res

def live_verdict(res, missing, sighted, min_covered=0.9, min_relays=1):
    """(passed, the relays with a judged pair, those of them with no sighting, the share of the judged pairs that is
    covered). sighted: url -> its sightings while the oracle listened. Fewer than min_relays relays with a judged pair fail."""
    reached = sorted(u for u, r in res["relays"].items() if r["agreed"])
    silent = [u for u in reached if not sighted.get(u)]
    share = res["covered"] / res["judged"] if res["judged"] else 0.0
    return len(reached) >= max(min_relays, 1) and not missing and not res["later"] and not silent and share >= min_covered, reached, silent, share

def print_relays(relays, downs, with_cover=True):
    for u, r in sorted(relays.items()):
        print("relay    %s: %d pairs, %d judged (both sockets within 2 s, %.1f%%), %d relay diverged%s; "
              "socket time difference median %s ms, p99 %s ms; %d reconnects" % (
                  u, r["pairs"], r["agreed"], 100 * r["agreed"] / r["pairs"], r["diverged"],
                  ", %d covered" % r["covered"] if with_cover else "", quantile(r["diffs"], 0.5), quantile(r["diffs"], 0.99), len(downs.get(u, []))))
        r["diverged"] and print("detail   %s: of the relay diverged, %d came on one socket while the other was down or not yet "
                                "live; lowest minutes (judged share): %s" % (
                                    u, r["down"], ", ".join("%s %.1f%%" % (utc(t)[11:16], 100 * x) for x, t in r["low"])))
        for n, down, back, why in downs.get(u, [])[:10]:
            print("down     %s socket %d from %s to %s: %s" % (u, n, utc(down), utc(back) if back else "the end", why))

def subwindow(t_from, t_to, size, rnd):
    """A random window of at most size seconds inside [t_from, t_to], or None when that range is empty."""
    if t_to <= t_from:
        return None
    a = t_from + int(rnd.random() * max(0, t_to - t_from - size))
    return a, min(t_to, a + size)

def window_verdict(got, first, unserved=()):
    """(missing, counted, extra) of one walk. got: the ids of the walk; first: the ids of the record in the same
    window; unserved: the ids that the neg session counted unserved (none for req). missing: walk ids with no
    sighting that the session did not count; counted: walk ids with no sighting that it did count; extra: record ids
    that the walk lacks. An unserved id that has a sighting is found: it is in neither set."""
    absent = set(got) - set(first)
    counted = absent & set(unserved)
    return absent - counted, counted, set(first) - set(got)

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
def check_agreement(opt):
    """The agreement of the two sockets per relay, from the log alone (no SQL)."""
    done, spans, downs = load_log(opt.log)
    res = judge_live(pairs_of(opt.log), spans)
    print("oracle agreement: listened %d s; %d relays reached of %d; %d pairs, %d judged" % (
        (done["end_ms"] - done["start_ms"]) / 1000, len(res["relays"]), len(done["relays"]), sum(r["pairs"] for r in res["relays"].values()),
        res["judged"]))
    print_relays(res["relays"], downs, False)

def owed(lines, folder, at_once=100000):
    """Of the pairs with no sighting, lines (url, id, kind, size), those that the record must hold: the event of the log is
    valid and not too large, came in no message over the limit, and is not ephemeral. `at_once` pairs for each reading
    of the events."""
    while part := [l.rstrip("\n").split("\t") for l in itertools.islice(lines, at_once)]:
        want, good = {eid for _, eid, _, _ in part}, set()
        for line in open(os.path.join(folder, "events.jsonl")):
            e = json.loads(line)["event"]
            if e.get("id") in want and e["id"] not in good and (canonical_size(e) or 0) <= MAX_EVENT and valid(e):
                good.add(e["id"])
        for url, eid, kind, size in part:
            if eid in good and int(size) <= MAX_MESSAGE and not 20000 <= int(kind) < 30000:
                yield url, eid

def check_live(opt):
    if not os.path.exists(os.path.join(opt.log, "done")):
        sys.exit("oracle: no finished log in %s; start it with the run:\n  python3 tests/acceptance/oracle/oracle.py listen "
                 "--relays config/tracer-relays.txt --count 4 --seconds 3600 --out %s" % (opt.log, opt.log))
    meta, spans, downs = load_log(opt.log)
    ran, now = (meta["end_ms"] - meta["start_ms"]) / 1000, ms()
    def sessions(url):   # the live sessions of the relay that reach into the log
        return [(int(a), int(b) if int(b) > 0 else now) for a, b, status in sql(
            "SELECT toUnixTimestamp64Milli(s.started) AS from_ms, toUnixTimestamp64Milli(s.ended) AS to_ms, toString(s.status) "
            "FROM %s.sessions AS s FINAL INNER JOIN %s AS r ON r.id = s.relay "
            "WHERE s.method = 'live' AND r.nurl = %s AND from_ms <= %d AND (to_ms <= 0 OR to_ms >= %d)"
            % (DB, RELAYS, quote(url), meta["end_ms"], meta["start_ms"])) if status not in NOTHING]
    def found(covered):
        return {(u, i): live == "1" for u, i, live in sql(
            "SELECT p.url, p.id, toString(max(toString(s.method) IN (%s))) FROM pairs AS p INNER JOIN (SELECT r.nurl AS url, lower(hex(s.id)) AS id, "
            "s.method AS method FROM %s.sightings AS s INNER JOIN %s AS r ON r.id = s.relay WHERE s.src = 0 "
            "AND s.created_at IN (SELECT created_at FROM pairs)) AS s ON s.url = p.url AND s.id = p.id GROUP BY p.url, p.id"
            % (",".join(quote(m) for m in LIVE), DB, RELAYS),
            ("pairs", "url String, id String, created_at UInt64", [(p.url, p.id, p.created) for p in covered]))}
    with tempfile.TemporaryFile("w+", dir=opt.log) as lost:
        absent = itertools.count()
        def lose(p):
            next(absent)
            lost.write("%s\t%s\t%d\t%d\n" % (p.url, p.id, p.kind, p.size))
        res = judge_live(pairs_of(opt.log), spans, sessions, found, lose)
        if not res["judged"]:
            sys.exit("oracle: no pair that both sockets got within 2 s on %d relays: the check cannot judge" % len(meta["relays"]))
        lost.seek(0)
        missing, first = 0, []
        for k in owed(lost, opt.log):
            missing += 1
            len(first) < 20 and first.append(k)
    sighted = {u: int(n) for u, n in sql(
        "SELECT r.nurl, toString(count()) FROM %s.sightings AS s INNER JOIN %s AS r ON r.id = s.relay "
        "WHERE r.nurl IN (%s) AND s.src = 0 AND s.first_seen >= fromUnixTimestamp64Milli(toInt64(%d)) "
        "AND s.first_seen < fromUnixTimestamp64Milli(toInt64(%d)) GROUP BY r.nurl"
        % (DB, RELAYS, ",".join(quote(norm(u)) for u in meta["relays"]), meta["start_ms"], meta["end_ms"]))}
    ok, reached, silent, share = live_verdict(res, missing, sighted, opt.min_covered, opt.min_relays)
    pairs = sum(r["pairs"] for r in res["relays"].values())
    print("oracle live: listened %d s; %d relays reached of %d; %d pairs; %d judged (both sockets within 2 s); %d relay "
          "diverged; %d judged inside a covering session (%.1f%% of the judged pairs); %d missing; %d found only by another "
          "method; %d left out (invalid, too large or ephemeral)" % (
              ran, len(reached), len(meta["relays"]), pairs, res["judged"], pairs - res["judged"],
              res["covered"], 100 * share, missing, res["later"], next(absent) - missing))
    print_relays(res["relays"], downs)
    for u, i in first:
        print("missing  %s  %s" % (u, i))
    for p in res["first"]:
        print("later    %s  %s: no live sighting inside a covering live session" % (p.url, p.id))
    for u in silent:
        print("silent   %s: the oracle judged pairs of it, the record has no sighting while the oracle listened" % u)
    ran < opt.min_seconds and print("short    the listener ran %d s, under %d s" % (ran, opt.min_seconds))
    len(reached) < opt.min_relays and print("reached  %d relays with a judged pair, under %d" % (len(reached), opt.min_relays))
    share < opt.min_covered and print("covered  %.1f%% of the judged pairs, below %.0f%%" % (100 * share, 100 * opt.min_covered))
    sys.exit(0 if ok and ran >= opt.min_seconds else 1)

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
    neg = opt.method == "neg"
    fresh = neg and opt.fresh
    deadline, checked, seen, fail = time.time() + (opt.wait if fresh else 0), [], set(), False
    since = "AND s.started >= fromUnixTimestamp64Milli(toInt64(%d))" % run_start(opt.run) if opt.in_run else ""
    # neg: the ids that the session counted unserved, and only a session whose `unserved` can hold them all
    # (docs/EXIT.md#release). req: no such id, so the history oracle counts every walk id with no sighting.
    unserved_ids = "arrayStringConcat(arrayMap(x -> lower(hex(x)), s.unserved), ',')" if neg else "''"
    listed = "AND s.missing <= %d" % UNSERVED_MAX if neg else ""
    while True:
        rows = sql("SELECT r.nurl, toString(s.id), toString(s.t_from), toString(s.t_to), toString(toUnixTimestamp64Milli(s.started)), %s "
                   "FROM %s.sessions AS s FINAL INNER JOIN %s AS r ON r.id = s.relay "
                   "WHERE toString(s.method) = %s AND toString(s.status) = 'ok' AND s.t_to > s.t_from AND s.t_from < %d %s %s %s "
                   "ORDER BY %s LIMIT 1 BY r.nurl" % (unserved_ids, DB, RELAYS, quote(opt.method), day,
                   "AND s.ended >= now64(3) - INTERVAL %d SECOND" % opt.fresh if fresh else "", since, listed,
                   "s.ended DESC" if fresh else "rand()"))
        for url, sid, t_from, t_to, started, unserved in rows:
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
            missing, counted, extra = window_verdict(got, first, filter(None, unserved.split(",")))
            why = explain(url, extra, int(started), first) if neg else {}
            other = sorted(i for i in extra if neg and not why.get(i))
            wrong = bool(missing or other)
            if not got and not wrong:
                print("skip     %s: the oracle walk gave no event" % url)
                continue
            fail |= wrong
            checked.append(url)
            kinds = ", ".join("%s %d" % (w, sum(v == w for v in why.values())) for w in ("have", "replaced", "deleted", "expired"))
            print("%s %s session %s window %d..%d: walk %d, record %d, missing %d, %sextra %d%s" % (
                "FAIL " if wrong else "ok   ", url, sid, win[0], win[1], len(got), len(first), len(missing),
                "unserved %d, " % len(counted) if neg else "", len(extra),
                " (%s, other %d)" % (kinds, len(other)) if neg else ""))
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

# --- check-states: the life cycle computed again (docs/spec/census.md#life-cycle, #health-evidence) -------------
ANSWERS = ("auth-required", "payment-required", "pow", "restricted", "blocked", "invalid", "unsupported", "duplicate",
           "mute", "error")  # CLOSED prefixes other than rate-limited: the relay answered NIP-01
DAY_MS = 86400 * 1000
WEEK_MS = 7 * DAY_MS          # the 503 rule and down-7d
REFUSED_MS = 30 * DAY_MS      # refused-30d
TOL_MS = 600 * 1000           # the spec does not fix to the minute which time a day rule reads (the connection, the
                              # start or the end of the round): inside this margin of a limit both answers pass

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

def age_rule(now, ref, limit):
    """A day rule "ref is `limit` old or more" at time now, with ref an interval (lo, hi) or None (not known):
    "yes", "no" or "either" (inside TOL_MS of the limit, or ref not known)."""
    if ref is None:
        return "either"
    if now - ref[1] >= limit + TOL_MS:
        return "yes"
    if now - ref[0] < limit - TOL_MS:
        return "no"
    return "either"

def start_state(state, health, outcome, nfail=(0,), run=(0,), last=None, valid=None, refused=None, since=0):
    """The life cycle of a relay at the start of the judged rounds. nfail and run: the values it can have (failed
    rounds toward down, failed collect connections toward the next failed round: relay_state_log does not keep them);
    last: (lo, hi) of its last answered round, or None; valid: (lo, hi) of its validation, or None; refused: (lo, hi)
    of the first refused round of its current run of refusals, or None; since: no row before this time counts."""
    return {"state": state, "health": health, "outcome": outcome, "nfail": nfail, "run": run, "last": last,
            "valid": valid, "refused": refused, "since": since}

def judge_relay(rounds, rows, start, want=None):
    """The relay_state_log rows (round, to_state, health, round outcome, reason) that the rules of
    docs/spec/census.md#life-cycle and #health-evidence write for one relay. Each place where the rules allow two
    answers (the values the log does not keep, a day rule inside TOL_MS, the time a state rule is read at) is a branch;
    the function returns the distinct row lists of every branch. With want, a branch that writes a row other than the
    next row of want stops, so the result is [want] when the log is one answer of the rules, else [].
    rounds: (round, started_ms, finished_ms, status) in time order; rows: the relay's checks rows (dicts); start: see
    start_state. The readings of the rules:
    - a census connection belongs to the round its `round` column names; a collect row to the slice that holds `at`;
      a live row counts for every slice that overlaps [at, last_at];
    - every fresh connection is one round outcome, in the order of `at`; a slice with a live row and no fresh
      connection is one answered round (a `skip` row, or an open that succeeded with no read row, is no round; an
      unknown one: either); a slice stored as unknown is one unknown round for every active relay, and
      for a dormant relay only when the census checked it in that slice (else either);
    - three failed collect connections in a row are one failed round (each further three one more); an answered or
      limited round, and an unknown slice, end that run;
    - a failed or refused connection while a live row overlaps the slice is limited at once (a failed collect
      connection does not count toward its run of three), unless the dial guard refused it;
      a 503 without Retry-After with a host socket open is limited when the last answered round is at most 7 days old;
    - "In a row": a failed round adds to the run toward down; an answered or limited round ends it, and so does an
      unknown slice (one relay's unknown outcome in a slice stored ok: either); a refused round neither adds to it nor ends it;
    - the run of refusals starts at the first refused round; an answered, limited or failed round ends it, an unknown
      round does not;
    - at the end of a slice, an active relay goes dormant: `down-7d` when its health is down and its last answered
      round (else its validation) is 7 days old or more; `refused-30d` when the first refused round of its run is 30
      days old or more. In a slice where the relay had a round that is not unknown the change must happen; in a slice
      with no round of the relay, or an unknown one, it may. The change row leaves `active` with health unknown; it may
      also be the row of the slice's last outcome change (one row for both changes);
    - a dormant relay: its outcome changes are written with health unknown; an answered round makes it active and up;
    - an alias or blocked relay is never judged by a round: no row."""
    since = start["since"]
    rows = [r for r in rows if r["at"] >= since]
    branches = {}
    for nf in start["nfail"]:
        for rn in start["run"]:
            b = (start["state"], start["health"], start["outcome"], nf, rn, start["last"], start["refused"], ())
            branches[b] = b
    valid = start["valid"]

    def emit(b, row):
        st, h, o, nf, rn, last, ref, out = b
        out = out + (row,)
        if want is not None and (len(out) > len(want) or want[len(out) - 1] != row):
            return None
        return (row[1], row[2], row[3], nf, rn, last, ref, out)

    def outcome(b, rid, at, o):
        """b after one round outcome o at time at (the effects of the life cycle table), or None."""
        st, h, old, nf, rn, last, ref, out = b
        if st == "dormant":
            if o == "answered":
                return emit((st, h, old, 0, 0, (at, at), None, out), (rid, "active", "up", "answered", ""))
            if o == old:
                return b
            return emit((st, h, old, nf, rn, last, ref, out), (rid, "dormant", "unknown", o, ""))
        new = h
        if o == "answered":
            new, nf, rn, last, ref = "up", 0, 0, (at, at), None
        elif o == "failed":
            nf += 1
            new = "down" if nf >= 3 else h
            ref = None
        elif o == "limited":
            nf, rn, ref = 0, 0, None
        elif o == "unknown":
            nf, rn = 0, 0
        elif o == "refused" and ref is None:
            ref = (at, at)
        b = (st, h, old, nf, rn, last, ref, out)
        if (new, o) == (h, old):
            return (st, new, o, nf, rn, last, ref, out)
        return emit(b, (rid, "active", new, o, ""))

    def dormant(b, rid, b_end, must):
        """The branches after the state rules at the end of a slice; must: a missed change is wrong."""
        st, h, o, nf, rn, last, ref, out = b
        if st != "active":
            return [b]
        reasons = []
        down = age_rule(b_end, last if last is not None else valid, WEEK_MS) if h == "down" else "no"
        refd = age_rule(b_end, ref, REFUSED_MS) if ref is not None else "no"
        for reason, verdict in (("down-7d", down), ("refused-30d", refd)):
            if verdict != "no":
                reasons.append((reason, verdict == "yes" and must))
        if not reasons:
            return [b]
        res = [] if any(m for _, m in reasons) else [b]
        for reason, _ in reasons:
            row = (rid, "dormant", "unknown", o, reason)
            moved = (st, h, o, 0, 0, last, ref, out)
            for c in (emit(moved, row),
                      emit((st, h, o, 0, 0, last, ref, out[:-1]), row) if out and out[-1][0] == rid else None):
                if c is not None:
                    res.append(c)
        return res

    for rid, a, b_end, status in rounds:
        if b_end <= since:
            continue
        live = any(r["type"] == "live" and r["at"] <= b_end and r["last_at"] >= a for r in rows)
        census = [r for r in rows if r["method"] < 128 and r["round"] == rid and r["type"] != "live"]
        collect = [r for r in rows if r["method"] >= 128 and a <= r["at"] < b_end and r["type"] != "live"]
        conns = sorted([(c, False) for c in connections(census)] + [(c, True) for c in connections(collect)],
                       key=lambda c: c[0][0]["at"])
        nxt = {}
        for b in branches.values():
            st = b[0]
            if st in ("alias", "excluded"):
                nxt[b] = b
                continue
            cur, own = [b], False
            if status == "unknown":
                own = st == "active" or bool(census)
                cur = [c for c in (outcome(b, rid, a, "unknown"),) if c is not None]
                if not own:
                    cur.append(b)
                ends = []
                for c in cur:
                    ends += dormant(c, rid, b_end, False)
            else:
                # Each branch with its flag: the relay had a round in this slice that is not unknown (the state
                # rules must then fire at the end of the slice; else they may).
                cur = [(b, False)]
                for (op, rd), by_collect in conns:
                    o = connection_outcome(op, rd)
                    if o is None:
                        continue
                    step = {}
                    for c, m in cur:
                        os_ = [o]
                        if o == "503":
                            v = age_rule(op["at"], c[5], WEEK_MS + 1) if c[5] is not None else "yes"
                            os_ = {"yes": ["failed"], "no": ["limited"], "either": ["failed", "limited"]}[v]
                        for o2 in os_:
                            cc = c
                            if o2 == "failed" and by_collect and not live:   # beside a live row: limited at once
                                rn = cc[4] + 1
                                cc = cc[:4] + (rn,) + cc[5:]
                                if rn % 3:
                                    step[(cc, m)] = None
                                    continue
                            if o2 in ("failed", "refused") and live:
                                o2 = "limited"
                            o2 = "failed" if o2 == "guard" else o2
                            n = outcome(cc, rid, op["at"], o2)
                            if n is not None:
                                step[(n, m or o2 != "unknown")] = None
                                if o2 == "unknown" and n[3:5] != cc[3:5]:
                                    # One relay's unknown outcome in a round stored ok: "a round stored as unknown"
                                    # ends the run; whether this one does too, the text does not say: both.
                                    step[(n[:3] + cc[3:5] + n[5:], m)] = None
                    cur = list(step)
                outs = [connection_outcome(*cn) for cn, _ in conns]
                if live and all(x in (None, "unknown") for x in outs):
                    ans = [(c, True) for c in (outcome(b, rid, a, "answered"),) if c is not None]
                    # A skip row, or an open with no read row, is no round: the live row answers the slice. An
                    # unknown check is a fault on the census side, "never counted as relay evidence": read as a
                    # round it gives the slice its unknown outcome, read as no round the live row answers: both.
                    cur = cur + ans if "unknown" in outs else ans
                ends = []
                for c, m in cur:
                    ends += dormant(c, rid, b_end, m)
            for e in ends:
                nxt[e] = e
        branches = nxt
        if not branches:
            break
    outs = sorted({b[7] for b in branches.values()})
    if want is not None:
        return [list(o) for o in outs if len(o) == len(want)]
    return [list(o) for o in outs]

def life_cycle_before(entries, start, evidence):
    """The start_state of a relay at time start (RUN_START, or the time of a row with no round) from its
    relay_state_log rows up to it (at, from, to, health, outcome, reason, round) and evidence: (newest answered read
    row, newest answered read or live row) of the 8 days before RUN_START, outside unknown slices, or (None, None); or
    None when no evidence was read (a time inside the run): then the last answered round lies anywhere between the
    newest answered row and the row after it (or start)."""
    at, _, st, h, o, _, _ = entries[-1]
    # One or two failed rounds leave the health, and a refused round leaves their number; one unknown connection in a
    # round stored ok does too. The log does not keep it.
    nfail = ((3,) if h == "down" else (0,) if st != "active" else (1, 2) if o == "failed" else
             (0, 1, 2) if o in ("refused", "unknown") else (0,))
    run = (0, 1, 2) if st == "active" else (0,)
    # The last answered round: after the newest log row with outcome answered, before the row after it (or RUN_START).
    last = None
    idx = [i for i, e in enumerate(entries) if e[4] == "answered"]
    if idx:
        i = idx[-1]
        lo, hi = entries[i][0], entries[i + 1][0] if i + 1 < len(entries) else start
        if evidence is not None:
            e_read, e_all = evidence
            lo = max(lo, e_read or lo)
            hi = min(hi, e_all) if e_all else min(hi, start - 8 * DAY_MS)
        last = (lo, max(lo, hi))
    valid = next(((e[0], e[0]) for e in reversed(entries) if e[5] == "validated"), None)
    # The first refused round of the current run of refusals: unknown rounds neither end nor clear it.
    refused = None
    for e in reversed(entries):
        if e[2] != "active" or e[4] not in ("refused", "unknown"):
            break
        if e[4] == "refused":
            refused = (e[0], e[0])
    return start_state(st, h, o, nfail, run, last, valid, refused)

# The closed list of reasons of a relay_state_log row that no census round wrote (round 0, docs/spec/data.md#relays):
# validation, the alias test and re-test, `relay block` and `unblock`, `relay alias` (`operator`), a URL of a
# `[collect] relays` list (`listed`) and an import (`import:<id>`). Such a row also has no round outcome
# (docs/spec/data.md#postgresql: NULL when no round wrote the row).
NO_ROUND_REASONS = ("validated", "alias-test", "alias-retest", "relay-block", "relay-unblock", "operator", "listed")

def no_round_row(e):
    """e: a relay_state_log entry (at, from, to, health, outcome, reason, round) with no round. True only when its
    reason is one of the closed list and it has no round outcome; any other row (reason `round`, `down-7d`,
    `refused-30d`, another word, or a round outcome) is a census rule hidden behind round 0."""
    return e[4] == "" and (e[5] in NO_ROUND_REASONS or re.fullmatch(r"import:[0-9]+", e[5]) is not None)

def log_row(e):
    """The form of a relay_state_log entry that judge_relay writes: (round, to, health, outcome, reason of a dormant
    change)."""
    return (e[6], e[2], e[3], e[4], e[5] if e[2] == "dormant" and e[1] == "active" else "")

def judge_log(rounds, earlier, entries, rows, start, horizon, evidence=(None, None)):
    """One relay against the rules. rounds: the judged rounds (round, started_ms, finished_ms, status), in time order;
    earlier: the ids of the rounds that started before RUN_START; entries: its relay_state_log rows (at, from, to,
    health, outcome, reason, round) in time order; rows: its checks rows; start: RUN_START; horizon: the end of the
    last judged round. Rows with no round in the run cut the judged rounds into parts: a round belongs to the part
    in which it finished. A row with no round is taken as given (its state and health; its round outcome the one before
    it, or none), and each part is computed again from its start. The start of the first part: the rows before
    RUN_START; with none, a first row with no round of the closed list is taken as given (the part before it judges
    nothing), else the relay starts as the rules make a new relay: active, health unknown, no outcome.
    Returns None when the relay has no row in the run or before it, else a dict: rounds (the rounds judged), given
    (rows with no round taken as given), fresh (started as a new relay), odd (rows with no round outside the closed
    list), want and got (the first part that differs, else None)."""
    judged_ids = {r[0] for r in rounds}
    before = [e for e in entries if (e[0] < start and e[6] not in judged_ids) or (e[6] in earlier)]
    during = [e for e in entries if e[6] in judged_ids or (e[6] == 0 and start <= e[0] <= horizon)]
    if not before and not during:
        return None
    res = {"rounds": 0, "given": 0, "fresh": False, "odd": [], "want": None, "got": None}
    res["odd"] = [e for e in during if e[6] == 0 and not no_round_row(e)]
    if res["odd"]:
        return res
    marks = [e for e in during if e[6] == 0]
    for i in range(len(marks) + 1):
        lo = marks[i - 1][0] if i else None
        hi = marks[i][0] if i < len(marks) else None
        part = [r for r in rounds if (lo is None or r[2] > lo) and (hi is None or r[2] <= hi)]
        ids = {r[0] for r in part}
        want = [log_row(e) for e in during if e[6] in ids]
        if i == 0:
            if before:
                starts = [life_cycle_before(before, start, evidence)]
            elif marks and not want:
                continue   # the relay had no row yet: the part before its first row with no round judges nothing
            else:
                starts = [start_state("active", "unknown", "", since=start)]
                res["fresh"] = True
        else:
            m = marks[i - 1]
            res["given"] += 1
            if m[5] == "validated":
                starts = [start_state(m[2], m[3] or "unknown", "", valid=(m[0], m[0]), since=m[0])]
            else:
                upto = [e for e in entries if e[0] <= m[0]]
                s0 = dict(life_cycle_before(upto, m[0], None), since=m[0])
                prev = next((e[4] for e in reversed(upto) if e[4]), "")
                starts = [s0] + ([dict(s0, outcome=prev)] if prev else [])
        res["rounds"] += len(part)
        if not any(judge_relay(part, rows, s0, want) for s0 in starts):
            got = judge_relay(part, rows, starts[0])
            res["want"], res["got"] = want, got[0] if got else []
            return res
    return res

def by_relay(rows):
    """(relay, its rows) of (relay, row) in the order of the relay."""
    for relay, got in itertools.groupby(rows, key=lambda r: r[0]):
        yield relay, [x for _, x in got]

def side_by_side(left, right):
    """(relay, its rows left, its rows right) for each relay of two by_relay(), in the order of the relay."""
    a, b = next(left, None), next(right, None)
    while a or b:
        relay = min(x[0] for x in (a, b) if x)
        yield relay, a[1] if a and a[0] == relay else [], b[1] if b and b[0] == relay else []
        a = next(left, None) if a and a[0] == relay else a
        b = next(right, None) if b and b[0] == relay else b

def check_states(opt):
    start, end = run_start(opt.run), run_end(opt.run)
    rounds_all = [(int(r), int(a), int(b), st) for r, a, b, st in sql(
        "SELECT round, toUnixTimestamp64Milli(started), toUnixTimestamp64Milli(finished), toString(status) FROM %s.rounds "
        "WHERE started >= fromUnixTimestamp64Milli(toInt64(%d)) - %d AND finished > started ORDER BY started"
        % (DB, start, 8 * DAY_MS))]
    rounds = [r for r in rounds_all if start <= r[1] < end]
    if not rounds:
        sys.exit("oracle: no finished census round that starts in [RUN_START, RUN_END): the census part of the run cannot be judged")
    judged_ids = {r[0] for r in rounds}
    horizon = max(r[2] for r in rounds)
    earlier = {r[0] for r in rounds_all if r[1] < start}
    # The newest answer of each relay in the 8 days before RUN_START (the 503 rule and down-7d), outside unknown slices.
    unk = [(a, b) for rid, a, b, st in rounds_all if st == "unknown" and a < start]
    outside = " AND ".join("NOT (t >= %d AND t < %d)" % (a, b) for a, b in unk) or "1"
    evidence = {}
    for relay, e_read, e_all in sql(
            "SELECT relay, maxIf(t, type = 'read'), max(t) FROM (SELECT relay, toString(type) AS type, "
            "toUnixTimestamp64Milli(if(type = 'live', ifNull(last_at, at), at)) AS t FROM %s.checks "
            "WHERE relay != 0 AND at >= fromUnixTimestamp64Milli(toInt64(%d)) - %d AND at < fromUnixTimestamp64Milli(toInt64(%d)) "
            "AND (type = 'live' OR (type = 'read' AND (toString(status) = 'ok' OR auth_challenge "
            "OR (toString(status) = 'fail' AND toString(reason) IN (%s))))) "
            "AND round NOT IN (SELECT round FROM %s.rounds WHERE toString(status) = 'unknown')) WHERE %s GROUP BY relay"
            % (DB, start, 8 * DAY_MS, start, ", ".join(quote(x) for x in ANSWERS), DB, outside)):
        evidence[int(relay)] = (int(e_read) or None, int(e_all) or None)
    # PostgreSQL holds the authority of relay_state_log (docs/spec/data.md#relays: the ClickHouse copy comes after it).
    entries_of = by_relay((int(relay), (int(at), f, t, h, o, reason, int(rid))) for relay, at, f, t, h, o, reason, rid in pgsql_rows(
        "SELECT relay, floor(extract(epoch FROM at) * 1000)::bigint, coalesce(from_state, ''), to_state, coalesce(health, ''), "
        "coalesce(round_outcome, ''), reason, coalesce(round, 0) FROM relay_state_log ORDER BY relay, at"))
    rows_of_relay = by_relay((int(f[0]), {"type": f[1], "at": int(f[2]), "round": int(f[3]), "method": int(f[4]),
        "status": f[5], "reason": f[6], "http": int(f[7]), "retry": f[8] != "", "sockets": int(f[9]), "auth": f[10] == "1", "last_at": int(f[11])})
        for f in sql_rows("SELECT relay, toString(type), toUnixTimestamp64Milli(at), round, method, toString(status), toString(reason), "
                          "ifNull(http_status, 0), ifNull(retry_after, ''), host_sockets, auth_challenge, "
                          "ifNull(toUnixTimestamp64Milli(last_at), toUnixTimestamp64Milli(at)) FROM %s.checks "
                          "WHERE type IN ('open', 'read', 'live') AND relay != 0 AND at >= fromUnixTimestamp64Milli(toInt64(%d)) - 600000 "
                          "AND at < fromUnixTimestamp64Milli(toInt64(%d)) ORDER BY relay" % (DB, start, horizon)))
    states = {int(i): st for i, st in pgsql_rows("SELECT id, state FROM relay")}
    judged, nrounds, given, fresh, changes, ndiffer, bad = 0, 0, 0, 0, {}, 0, []
    def differ(*what):
        nonlocal ndiffer
        ndiffer += 1
        len(bad) < 20 and bad.append(what)
    known = {r[0] for r in rounds_all}
    for relay, entries, rows in side_by_side(entries_of, rows_of_relay):
        if not entries:
            # Checks rows in the run and no relay_state_log row at all: a new relay that wrote no row.
            if states.get(relay) in ("alias", "excluded") or not any(start <= f["at"] < end for f in rows):
                continue
            s0 = start_state("active", "unknown", "", since=start)
            judged += 1
            nrounds += len(rounds)
            fresh += 1
            if not judge_relay(rounds, rows, s0, []):
                got = judge_relay(rounds, rows, s0)
                differ(relay, [], got[0] if got else [])
            continue
        # A row of the run whose round id is in no finished round: rounds are written when they finish, so it is a
        # bogus round id; judge_log would drop it, so it counts as a difference here.
        lost = [e for e in entries if e[6] != 0 and e[6] not in known and start <= e[0] <= horizon]
        if lost:
            differ(relay, [(e[6], e[2], e[3], e[4], e[5]) for e in lost], ["a row whose round is in no finished round"])
        r = judge_log(rounds, earlier, entries, rows, start, horizon, evidence.get(relay, (None, None)))
        if r is None:
            continue
        if r["odd"]:
            # A row with no round that no user transition, validation or alias test writes: a round rule wrote it
            # without its round, so it cannot be judged, and it counts as a difference.
            differ(relay, [(0, e[2], e[3], e[4], e[5]) for e in r["odd"]], ["a row of a round rule with no round"])
            continue
        judged += 1
        nrounds += r["rounds"]
        given += r["given"]
        fresh += r["fresh"]
        prev = None
        for e in entries:
            if e[6] in judged_ids or e[6] == 0 and start <= e[0] <= horizon:
                if prev is not None and e[2] != prev:
                    k = (e[5] if e[2] == "dormant" and e[1] == "active" else "") or "%s to %s" % (prev, e[2])
                    changes[k] = changes.get(k, 0) + 1
            prev = e[2]
        if r["want"] is not None:
            differ(relay, r["want"], r["got"])
    print("oracle states: %d census rounds in [RUN_START, RUN_END) (%d unknown); %d relays judged over %d relay rounds; "
          "state changes: %s; %d rows with no round taken as given; %d relays with no row before RUN_START (or none at "
          "all) started as a new relay; %d differ"
          % (len(rounds), sum(r[3] == "unknown" for r in rounds), judged, nrounds,
             ", ".join("%s %d" % kv for kv in sorted(changes.items())) or "none", given, fresh, ndiffer))
    for relay, want, got in bad:
        print("differ   relay %d: relay_state_log %s · computed %s" % (relay, want[:6], got[:6]))
    sys.exit(0 if judged and not bad else 1)

# --- self-test ---------------------------------------------------------------------------------------------------
def write_log(folder, relays, end, marks, rows):
    """A log as `listen` writes it. marks: (url, socket, what, ms); rows: (url, id, receive ms, socket)."""
    with open(os.path.join(folder, "pairs.tsv"), "w") as f:
        f.writelines("%s\t%s\t1700000000\t%d\t1\t300\t%d\n" % row for row in rows)
    with open(os.path.join(folder, "sockets.tsv"), "w") as f:
        f.writelines("%s\t%d\t%s\t%d\t%s\n" % (*m, "IncompleteReadError" if m[2] == "down" else "") for m in marks)
    with open(os.path.join(folder, "done"), "w") as f:
        json.dump({"start_ms": 0, "end_ms": end, "relays": relays, "sockets": SOCKETS}, f)

def two_sockets():
    """The live check on a hand-made two-socket log, read from files as a real log is."""
    R, Q = "wss://r.example", "wss://q.example"
    i = lambda c: c * 64
    pairs = [  # (url, id, receive ms, socket)
        (R, i("a"), 10000, 0), (R, i("a"), 10500, 1),   # judged, covered, live sighting: found
        (R, i("b"), 20000, 0), (R, i("b"), 22000, 1),   # 2000 ms apart: judged; covered, no sighting: missing
        (R, i("c"), 30000, 0),                          # one socket, the other live: relay diverged
        (R, i("d"), 40000, 0), (R, i("d"), 42001, 1),   # 2001 ms apart: relay diverged
        (R, i("e"), 60000, 1),                          # one socket while socket 0 is down: relay diverged
        (R, i("f"), 98100, 0), (R, i("f"), 97900, 1),   # judged; the earlier time is inside the session end margin
        (R, i("g"), 80000, 1), (R, i("g"), 80000, 0),   # judged, covered, found only by req: later
        (R, i("h"), 84000, 0), (R, i("h"), 84500, 0),   # one socket twice: relay diverged
        (R, i("a"), 99000, 0),                          # a later copy on one socket does not count
        (Q, i("a"), 50000, 0),                          # relay q: socket 1 never got EOSE: relay diverged
    ]
    marks = [(R, 0, "live", 0), (R, 1, "live", 0), (Q, 0, "live", 0), (R, 0, "down", 55000), (R, 0, "live", 70000),
             (R, 0, "end", 100000), (R, 1, "end", 100000), (Q, 0, "end", 100000), (Q, 1, "down", 3000)]
    with tempfile.TemporaryDirectory() as d:
        write_log(d, [R, Q], 100000, marks, pairs)
        _, spans, downs = load_log(d)
        v = list(pairs_of(d))
    assert spans[(R, 0)] == [(0, 55000), (70000, 100000)] and (Q, 1) not in spans, spans
    assert downs == {Q: [[1, 3000, None, "IncompleteReadError"]], R: [[0, 55000, 70000, "IncompleteReadError"]]}, downs
    assert [(p.url, p.time) for p in v] == sorted((p.url, p.time) for p in v), "by relay, then by time"
    v = {(p.url, p.id[0]): p for p in v}
    assert {i for (u, i), p in v.items() if p.agreed} == set("abfg") and len(v) == 9, v
    assert v[(R, "f")].time == 97900 and v[(R, "a")].diff == 500 and v[(R, "c")].diff is None, v
    assert (v[(R, "b")].diff, v[(R, "d")].diff) == (2000, 2001), "2000 ms apart is judged, 2001 ms is relay diverged"
    lost = []
    res = judge_live(v.values(), spans, lambda url: [(0, 100000)], lambda _: {(R, i("a")): True, (R, i("g")): False}, lost.append)
    assert (res["judged"], res["covered"]) == (4, 4) and [p.id[0] for p in lost] == ["b", "f"], res
    assert (res["later"], [p.id[0] for p in res["first"]]) == (1, ["g"]), res
    ok, reached, silent, share = live_verdict(res, 0, {R: 5, Q: 0})
    assert not ok and reached == [R] and silent == [] and share == 1, "q has no judged pair: not reached, so its 0 sightings are no fail"
    rep = res["relays"]
    assert (rep[R]["pairs"], rep[R]["agreed"], rep[R]["diverged"], rep[R]["down"], rep[R]["covered"]) == (8, 4, 4, 1, 4), rep[R]
    assert rep[Q]["diverged"] == 1 and rep[Q]["down"] == 1, rep[Q]
    assert rep[R]["low"] == [(0.5, 0), (0.5, 60000)] and (quantile(rep[R]["diffs"], 0.5), quantile(rep[R]["diffs"], 0.99)) == (500, 2001), rep[R]
    count = collections.Counter
    assert quantile(count([5, 1, 3, 3]), 0.5) == 3 and quantile(count([5, 1]), 0.99) == 5 and quantile(count(), 0.5) is None
    assert [rounded(x) for x in (59999, 60999, HOUR_MS + 59999)] == [59999, 60000, HOUR_MS], "few values, however long the log"
    new = new_ids()
    assert [new("x", 0), new("x", 1), new("x", 2 * HOUR_MS - 1), new("x", 4 * HOUR_MS)] == [True, False, False, True], "two hours of ids"
    judging()

def judging():
    """The verdict on hand-made pairs: 20 of each relay, all inside one covering session."""
    def relay(x, agreed, missing=0, later=0):
        """Relay x: `agreed` judged pairs (the first `missing` with no sighting, the next `later` found only by req), the
        rest of the 20 relay diverged."""
        u = "wss://%s.example" % x
        return [(Pair(u, "%064x" % n, 10000 + 1000 * n, 1, 1, 300, n < agreed, 5 if n < agreed else None, (0, 1)),
                 None if n < missing else n >= missing + later) for n in range(20)]
    def judge(*relays, silent=(), until=100000, left_out=False, min_covered=0.9, min_relays=1):
        pairs, lost = [p for r in relays for p, _ in r], []
        found = {(p.url, p.id): live for r in relays for p, live in r if live is not None}
        res = judge_live(pairs, {}, lambda url: [(0, until)], lambda _: found, lost.append)
        ok, _, quiet, share = live_verdict(res, 0 if left_out else len(lost), {p.url: p.url[6] not in silent for p in pairs}, min_covered, min_relays)
        return ok, len(lost), quiet, share
    a, b, c = (relay(x, 20) for x in "abc")
    assert judge(a, b, c, relay("d", 20))[0], "4 relays, every pair judged and found: pass"
    assert judge(a, b, c, relay("d", 15))[0], "relay diverged pairs are not judged and do not fail"
    assert judge(a, b, c, relay("d", 15, missing=2))[:2] == (False, 2), "a 75%-agreed relay with 2 judged covered pairs and no sighting fails"
    assert judge(a, b, c, relay("d", 20), silent="d")[::2] == (False, ["wss://d.example"]), "a reached relay with 0 sightings fails"
    assert not judge(a, b, c, relay("d", 20, later=1))[0], "a pair found only by req fails"
    assert judge(a, b, c, relay("d", 20, missing=1), left_out=True)[0], "a left-out pair is no fail"
    assert not judge(relay("a", 0), relay("b", 0), min_covered=0)[0], "no judged pair fails, whatever the share"
    assert judge(a, b, min_relays=2)[0] and not judge(a, b, relay("d", 0), min_relays=3)[0], "a relay with no judged pair is not reached"
    assert judge(a, until=19500)[::3] == (False, 0.4), "covered under 90% of the judged pairs fails"
    assert judge(a, relay("d", 2))[::3] == (True, 1.0), "the share is over the judged pairs, not over all logged pairs"
    # An hour ends between the two copies of a pair, and a session goes over it: one pair, judged and covered.
    edge = list(agreement([("u", "1", 7, HOUR_MS - 900, 1, 300, 1), ("u", "1", 7, HOUR_MS + 900, 1, 300, 0), ("u", "2", 7, HOUR_MS, 1, 300, 0),
                           ("u", "2", 7, HOUR_MS, 1, 300, 1)]))
    res = judge_live(edge, {}, lambda url: [(HOUR_MS - 9000, HOUR_MS + 9000)], lambda ps: {(p.url, p.id): True for p in ps})
    assert (res["judged"], res["covered"], res["later"]) == (2, 2, 0) and edge[0].sockets == (1, 0), (res, edge)

# A database client of the self-test. The record of FAKE_RELAYS relays: every pair that is asked for has a live
# sighting but the ids of FAKE_LOST; one census round every 30 min, in which each relay answers.
FAKE_CLIENT = r"""
import os, sys
q, relays, rounds, lost = sys.argv[-1] if "-c" in sys.argv else sys.argv[sys.argv.index("--query") + 1], *(int(os.environ[k]) for k in ("FAKE_RELAYS", "FAKE_ROUNDS")), os.environ["FAKE_LOST"].split()
say = lambda *row: print(*row, sep="	")
if "FROM pairs" in q:
    for line in sys.stdin:
        u, i, _ = line.split("	")
        i in lost or say(u, i, 1)
elif ".sessions" in q:
    say(0, 0, "ok"); say(0, 0, "refused_auth")
elif "GROUP BY r.nurl" in q:
    for r in range(relays): say("wss://r%d.example" % r, 5)
elif "GROUP BY relay" in q or "FROM relay" in q and "_log" not in q:
    pass
elif "relay_state_log" in q:
    for r in range(1, relays + 1): say(r, 1800000 + 100, "", "active", "up", "answered", "round", 1)
elif ".rounds" in q:
    for n in range(1, rounds + 1): say(n, n * 1800000, n * 1800000 + 9000, "ok")
elif ".checks" in q:
    for r in range(1, relays + 1):
        for n in range(1, rounds + 1):
            for what in ("open", "read"): say(r, what, n * 1800000 + 100, n, 1, "ok", "", 0, "", 0, 0, n * 1800000 + 100)
else:
    sys.exit("no answer to " + q)
"""

def whole():
    """check-live and check-states from the log and the client to the exit code, and their memory: the same for a log of
    four times the hours, with four times the pairs, and for a run with four times the relays."""
    here = os.path.dirname(os.path.abspath(__file__))
    vectors = [json.loads(l) for l in open(os.path.join(here, "..", "data", "events.jsonl"))]
    kind1 = [json.loads(base64.b64decode(v["raw_b64"])) for v in vectors if v["name"] == "valid kind 1"][0]
    global CH, PG
    before, environ = (CH, PG), dict(os.environ)
    def run(check, **opt):
        said = io.StringIO()
        tracemalloc.start()
        try:
            with contextlib.redirect_stdout(said):
                check(argparse.Namespace(**opt))
        except SystemExit as e:
            return e.code, tracemalloc.get_traced_memory()[1], said.getvalue()
        finally:
            tracemalloc.stop()
    def live(d, hours, relays=2, an_hour=500, lost=(), events=()):
        urls, end = ["wss://r%d.example" % x for x in range(relays)], hours * HOUR_MS
        write_log(d, urls, end, [(u, n, what, t) for what, t in (("live", 0), ("end", end)) for u in urls for n in range(SOCKETS)],
                  ((u, "%064x" % (x * 10**9 + k) if (x, k) not in lost else lost[(x, k)], 5000 + k * (HOUR_MS // an_hour) + 40 * n, n)
                   for k in range(hours * an_hour - 5) for x, u in enumerate(urls) for n in range(SOCKETS)))
        with open(os.path.join(d, "events.jsonl"), "w") as f:
            f.writelines(json.dumps({"event": e}) + "\n" for e in events)
        os.environ.update(FAKE_RELAYS=str(relays), FAKE_ROUNDS="0", FAKE_LOST=" ".join(lost.values() if lost else ()))
        return run(check_live, log=d, min_covered=0.9, min_relays=1, min_seconds=hours * 3600)
    try:
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "client.py"), "w") as f:
                f.write(FAKE_CLIENT)
            CH = PG = shlex.join([sys.executable, os.path.join(d, "client.py")])
            os.environ.update(CH=CH, PG=PG)  # so no installation is asked for
            few, many = live(d, 2), live(d, 8)
            assert few[0] == many[0] == 0 and "7990 pairs; 7990 judged" in many[2], (few, many)
            assert many[1] < 1.2 * few[1], "the memory of check-live grows with the log: %d B for 2 h, %d B for 8 h" % (few[1], many[1])
            forged = dict(kind1, id="ab" * 32)
            code, _, said = live(d, 2, lost={(0, 700): kind1["id"], (1, 3): forged["id"]}, events=[kind1, forged])
            assert code == 1 and "1 missing; 0 found only by another method; 1 left out" in said and "missing  wss://r0.example  " + kind1["id"] in said, said
            code, _, said = live(d, 2, lost={(1, 3): forged["id"]}, events=[kind1, forged])
            assert code == 0 and "0 missing" in said, "a pair whose event is not valid is left out: " + said
            for name, t in (("RUN_START", 1000), ("RUN_END", 48 * 1800000 + 60000)):
                with open(os.path.join(d, name), "w") as f:
                    f.write(str(t))
            got = []
            for relays in (10, 40):
                os.environ.update(FAKE_RELAYS=str(relays), FAKE_ROUNDS="48")
                got.append(run(check_states, run=d))
                assert got[-1][0] == 0 and "%d relays judged over %d relay rounds" % (relays, 48 * relays) in got[-1][2], got[-1]
            assert got[1][1] < 1.2 * got[0][1], "the memory of check-states grows with the relays: %s" % [g[1] for g in got]
    finally:
        CH, PG = before
        os.environ.clear(); os.environ.update(environ)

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
    two_sockets()
    whole()
    # check-windows: a sub-window of at most 1 h inside the range; an empty range gives none.
    rnd = random.Random(7)
    for _ in range(50):
        lo, hi = subwindow(1000, 100000, 3600, rnd)
        assert 1000 <= lo < hi <= 100000 and hi - lo <= 3600, (lo, hi)
    assert subwindow(10, 500, 3600, rnd) == (10, 500) and subwindow(5, 5, 3600, rnd) is None
    # A walk id with no sighting is missing, unless the neg session counted it unserved; an unserved id outside the
    # walk changes nothing, and one with a sighting is found.
    assert window_verdict({"a", "b", "c"}, {"a", "d"}) == ({"b", "c"}, set(), {"d"}), "req: every walk id with no sighting is missing"
    assert window_verdict({"a", "b", "c"}, {"a", "d"}, ["b", "x"]) == ({"c"}, {"b"}, {"d"}), "neg: b is counted, c is missing"
    assert window_verdict({"a", "b"}, {"a", "b"}, ["a"]) == (set(), set(), set()), "an unserved id with a sighting is found"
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
    def jr(rounds, rows, health, outcome, nfail, last):
        """The one row list of the rules, as (round, health, outcome)."""
        outs = judge_relay(rounds, rows, start_state("active", health, outcome, (nfail,), (0,),
                                                     None if last is None else (last, last), (0, 0)))
        assert len(outs) == 1, outs
        return [(r[0], r[2], r[3]) for r in outs[0]]
    fail3 = [row("open", 10000 * i, status="fail", reason="timeout") for i in (1, 2, 3)]
    assert jr(rds[:1], fail3, "up", "answered", 0, None) == [(1, "up", "failed")], "3 collect failures are one round"
    assert jr(rds[:1], fail3[:2], "up", "answered", 0, None) == [], "2 collect failures are no round"
    census = [row("open", 310000, 2, 1), row("read", 310500, 2, 1, status="fail", reason="auth-required")]
    assert jr(rds[:2], fail3 + census, "up", "answered", 0, None) == [(1, "up", "failed"), (2, "up", "answered")]
    unknown = [row("open", 610000 + 1000 * i, status="fail", reason="timeout") for i in range(9)]
    assert jr(rds[2:3], unknown, "up", "answered", 0, None) == [(3, "up", "unknown")], "an unknown slice judges nothing"
    refused = [row("open", 910000, 4, 1, status="fail", reason="http", http=429)]
    assert jr(rds[3:4], refused, "up", "answered", 0, None) == [(4, "up", "refused")], "a refusal moves no health"
    live = [row("live", 1000000, last=1100000)]
    assert jr(rds[3:4], refused + live, "up", "answered", 0, None) == [(4, "up", "limited")], "a live row makes it limited"
    assert jr(rds[3:4], live, "up", "failed", 1, None) == [(4, "up", "answered")], "a live slice is answered"
    lim_skip = [row("open", 910000, status="fail", reason="http", http=429), row("live", 910000, last=1300000),
                row("open", 1210000, 5, 1, status="skip", reason="monitor")]
    assert jr(rds[3:5], lim_skip, "up", "answered", 0, None) == [(4, "up", "limited"), (5, "up", "answered")], \
        "a skip row is no fresh connection: the live slice is answered"
    st0 = start_state("active", "up", "failed", (1,), (0,), None, (0, 0))
    assert judge_relay(rds[3:4], [row("open", 910000)] + live, st0) == [[(4, "active", "up", "answered", "")]], \
        "an open with no read row beside a live row is no round: the live row answers"
    unk_live = [row("open", 910000, 4, 1, status="unknown")] + live
    assert judge_relay(rds[3:4], unk_live, st0) == [[(4, "active", "up", "answered", "")],
                                                   [(4, "active", "up", "unknown", "")]], \
        "an unknown census check beside a live row: the unknown round, or the live row answers"
    one_fail = [row("open", 910000, status="fail", reason="timeout")] + live
    assert judge_relay(rds[3:4], one_fail, st0) == [[(4, "active", "up", "limited", "")]], \
        "one failed collect connection beside a live row is limited at once"
    assert judge_relay(rds[3:4], [row("open", 910000 + i, status="fail", reason="timeout") for i in range(3)] + live,
                       st0) == [[(4, "active", "up", "limited", "")]], "three failed beside a live row: limited"
    one_unk = [row("open", 10000, 1, 1, status="fail", reason="timeout"), row("open", 310000, 2, 1, status="unknown"),
               row("open", 910000, 4, 1, status="fail", reason="timeout"),
               row("open", 1210000, 5, 1, status="fail", reason="timeout")]
    a = [(1, "active", "up", "failed", ""), (2, "active", "up", "unknown", ""), (4, "active", "up", "failed", "")]
    assert judge_relay(rds[:2] + rds[3:5], one_unk, start_state("active", "up", "answered", (0,), (0,), None, (0, 0))) \
        == [a, a + [(5, "active", "down", "failed", "")]], "one relay's unknown in a round stored ok: the run ends or not"
    downs = [row("open", 1210000 + 1000 * i, status="fail", reason="port-closed") for i in range(6)]
    assert jr(rds[4:5], downs, "up", "failed", 1, None) == [(5, "down", "failed")], "down at 3 rounds"
    b503 = [row("open", 1210000, 5, 1, status="fail", reason="http", http=503, sockets=2)]
    assert jr(rds[4:5], b503, "up", "answered", 0, 1000000) == [(5, "up", "limited")], "503 with a socket: limited"
    assert jr(rds[4:5], b503, "up", "answered", 0, None) == [(5, "up", "failed")], "503 after 7 days: failed"
    # Rows with no round: only a user transition, a validation or an alias test leaves the relay out.
    assert no_round_row((0, "waiting", "active", "unknown", "", "validated", 0))
    assert no_round_row((0, "active", "excluded", "unknown", "", "relay-block", 0))
    for why in NO_ROUND_REASONS + ("import:12",):
        assert no_round_row((0, "active", "active", "unknown", "", why, 0)), why
    for why in ("relay-add", "relay-other", "import:", "import:x", "Validated", "round", "down-7d", "refused-30d", ""):
        assert not no_round_row((0, "active", "active", "unknown", "", why, 0)), why
    assert no_round_row((0, "alias", "active", "unknown", "", "alias-retest", 0))
    assert not no_round_row((0, "active", "dormant", "unknown", "", "down-7d", 0)), "a round rule with no round"
    assert not no_round_row((0, "active", "active", "up", "failed", "round", 0)), "a round outcome with no round"
    assert not no_round_row((0, "active", "active", "up", "", "", 0)), "no reason"
    # In a row (docs/spec/census.md#life-cycle): a limited round ends the run toward down, a refused round does not.
    r3 = rds[3:5] + [(6, 1500000, 1800000, "ok")]
    c = lambda at, rnd, **k: row("open", at, rnd, 1, status="fail", **k)
    lim = [c(910000, 4, reason="timeout"), c(1210000, 5, reason="timeout"), row("live", 1250000, last=1260000),
           c(1510000, 6, reason="timeout")]
    assert jr(r3, lim, "up", "failed", 1, None) == [(5, "up", "limited"), (6, "up", "failed")], \
        "a limited round ends the run: no down"
    ref = [c(910000, 4, reason="timeout"), c(1210000, 5, reason="http", http=429), c(1510000, 6, reason="timeout")]
    assert jr(r3, ref, "up", "failed", 1, None) == [(5, "up", "refused"), (6, "down", "failed")], \
        "a refused round leaves the run"
    # State changes (docs/spec/census.md#life-cycle): down-7d, refused-30d, the return of a dormant relay.
    T = 40 * DAY_MS   # the rounds of these cases start 40 days after the epoch of the test
    rd = [(7, T, T + 300000, "ok"), (8, T + 300000, T + 600000, "ok")]
    fail_c = [c(T + 10000, 7, reason="timeout")]
    st = lambda **k: start_state(**dict({"state": "active", "health": "down", "outcome": "failed", "nfail": (3,)}, **k))
    d7 = [(7, "dormant", "unknown", "failed", "down-7d")]
    assert judge_relay(rd[:1], fail_c, st(last=(T - 8 * DAY_MS,) * 2)) == [d7], "down 8 days after its last answer: dormant"
    assert judge_relay(rd[:1], fail_c, st(last=(T - DAY_MS,) * 2)) == [[]], "down a day after its last answer: active"
    assert judge_relay(rd[:1], fail_c, st(last=(T - DAY_MS,) * 2), want=d7) == [], "a down-7d after one day is wrong"
    assert judge_relay(rd[:1], [], st(last=(T - 8 * DAY_MS,) * 2)) == [[], d7], "no round of its own in the slice: either"
    assert judge_relay(rd[:1], fail_c, st(last=None, valid=(T - 9 * DAY_MS,) * 2)) == [d7], "never answered: from validation"
    unk_c = [row("open", T + 10000, 7, 1, status="unknown")]
    assert [(7, "active", "down", "unknown", "")] in judge_relay(rd[:1], unk_c, st(last=None, valid=(T - 9 * DAY_MS,) * 2)), \
        "only an unknown round of its own in the slice: the change may wait"
    assert judge_relay(rd[:1], fail_c, st(last=(T - 7 * DAY_MS + 60000,) * 2)) == [[], d7], "inside the margin: either"
    two = judge_relay(rd[:1], fail_c, st(health="up", nfail=(2,), last=(T - 8 * DAY_MS,) * 2))
    assert two == [[(7, "active", "down", "failed", ""), d7[0]], d7], "one row for both changes, or two rows"
    r30 = [(7, "dormant", "unknown", "refused", "refused-30d")]
    ref_c = [c(T + 10000, 7, reason="http", http=429)]
    up = lambda **k: st(health="up", outcome="refused", nfail=(0,), **k)
    assert judge_relay(rd[:1], ref_c, up(refused=(T - 31 * DAY_MS,) * 2)) == [r30], "refused for 31 days: dormant"
    assert judge_relay(rd[:1], ref_c, up(refused=(T - DAY_MS,) * 2), want=r30) == [], "a refused-30d after one day is wrong"
    assert judge_relay(rd[:1], fail_c, up(refused=(T - 31 * DAY_MS,) * 2)) == [[(7, "active", "up", "failed", "")]], \
        "a failed round ends the run of refusals"
    unk = [(7, T, T + 300000, "unknown"), (8, T + 300000, T + 600000, "ok")]
    assert judge_relay(unk, [c(T + 310000, 8, reason="http", http=429)], up(refused=(T - 31 * DAY_MS,) * 2)) \
        == [[(7, "active", "up", "unknown", ""), (7, "dormant", "unknown", "unknown", "refused-30d"),
             (8, "dormant", "unknown", "refused", "")],
            [(7, "active", "up", "unknown", ""), (8, "active", "up", "refused", ""), (8, "dormant", "unknown", "refused", "refused-30d")],
            [(7, "active", "up", "unknown", ""), (8, "dormant", "unknown", "refused", "refused-30d")],
            [(7, "dormant", "unknown", "unknown", "refused-30d"), (8, "dormant", "unknown", "refused", "")]], \
        "an unknown round keeps the run of refusals; in it the change may come, in the next refused round it must"
    dor = lambda **k: start_state(**dict({"state": "dormant", "health": "unknown", "outcome": "failed"}, **k))
    ok_c = [row("open", T + 10000, 7, 1), row("read", T + 10500, 7, 1)]
    assert judge_relay(rd[:1], ok_c, dor()) == [[(7, "active", "up", "answered", "")]], "a dormant relay that answers is active"
    assert judge_relay(rd[:1], fail_c, dor()) == [[]], "a dormant relay that fails again writes nothing"
    assert judge_relay(rd[:1], ref_c, dor()) == [[(7, "dormant", "unknown", "refused", "")]], "a new outcome of a dormant relay"
    assert judge_relay(rd, ok_c + fail_c, start_state("alias", "unknown", "")) == [[]], "an alias is never judged by a round"
    assert judge_relay(rd[:1], fail_c, st(health="up", nfail=(1, 2), last=(T - DAY_MS,) * 2)) == \
        [[], [(7, "active", "down", "failed", "")]], "one or two failed rounds: the log does not keep which"
    before = lambda o: life_cycle_before([(0, None, "active", "up", o, "round", 1)], 1000, None)["nfail"]
    assert [before(o) for o in ("answered", "limited", "failed", "refused", "unknown")] == \
        [(0,), (0,), (1, 2), (0, 1, 2), (0, 1, 2)], "the failed rounds before the start that each outcome leaves open"
    # judge_log: rows with no round are taken as given, and the rounds around them are computed again.
    # Entries: (at, from, to, health, outcome, reason, round); RUN_START 0; rounds 1, 2, 4, 5 of rds (3 is unknown).
    rk = [r for r in rds if r[3] == "ok"]
    hz = max(r[2] for r in rk)
    ans = lambda at, rnd: [row("open", at, rnd, 1), row("read", at + 500, rnd, 1)]
    bad_c = lambda at, rnd: [row("open", at, rnd, 1, status="fail", reason="timeout")]
    val = (150000, None, "active", "unknown", "", "validated", 0)
    good = judge_log(rk, set(), [val, (310000, "active", "active", "up", "answered", "round", 2)], ans(310000, 2), 0, hz)
    assert good["want"] is None and good["given"] == 1 and good["rounds"] == 4 and not good["fresh"], good
    wrong = judge_log(rk, set(), [val, (310000, "active", "active", "up", "failed", "round", 2)], ans(310000, 2), 0, hz)
    assert wrong["want"] == [(2, "active", "up", "failed", "")] and wrong["got"] == [(2, "active", "up", "answered", "")], wrong
    # A relay that was up before RUN_START fails round 1, then the operator makes it an alias: an alias has no rounds.
    old = (-DAY_MS, None, "active", "up", "answered", "validated", 9)
    alias = (350000, "active", "alias", "", "", "operator", 0)
    seq = [old, (300100, "active", "active", "up", "failed", "round", 1), alias]
    rws = bad_c(10000, 1) + ans(910000, 4)
    r = judge_log(rk, set(), seq, rws, 0, hz)
    assert r["want"] is None and r["given"] == 1 and r["rounds"] == 4, r
    r = judge_log(rk, set(), seq + [(1200100, "alias", "active", "up", "answered", "round", 4)], rws, 0, hz)
    assert r["want"] == [(4, "active", "up", "answered", "")] and r["got"] == [], "an alias is not judged by a round"
    # The part before the alias is judged too: a wrong health there is found.
    r = judge_log(rk, set(), [old, (300100, "active", "active", "down", "failed", "round", 1), alias], rws, 0, hz)
    assert r["want"] == [(1, "active", "down", "failed", "")], r
    # Blocked, then unblocked in the run: the next answered round writes up, with or without the old outcome.
    blk = [old, (100000, "active", "excluded", "", "", "relay-block", 0), (320000, "excluded", "active", "unknown", "", "relay-unblock", 0)]
    r = judge_log(rk, set(), blk + [(1200100, "active", "active", "up", "answered", "round", 4)], ans(910000, 4), 0, hz)
    assert r["want"] is None and r["given"] == 2, r
    # No row before RUN_START and a round row first: it starts as a new relay (active, unknown).
    r = judge_log(rk, set(), [(300100, None, "active", "up", "answered", "round", 1)], ans(10000, 1), 0, hz)
    assert r["want"] is None and r["fresh"] and r["rounds"] == 4, r
    r = judge_log(rk, set(), [(300100, None, "active", "up", "failed", "round", 1)], ans(10000, 1), 0, hz)
    assert r["want"] is not None, "a new relay that answered is up"
    # A row with no round outside the closed list is a difference; a relay with no row is not judged.
    r = judge_log(rk, set(), [old, (300100, "active", "dormant", "unknown", "", "down-7d", 0)], [], 0, hz)
    assert len(r["odd"]) == 1, r
    assert judge_log(rk, set(), [(hz + 1, None, "active", "unknown", "", "validated", 0)], [], 0, hz) is None
    print("oracle self-test ok")

def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="what", required=True)
    a = sub.add_parser("listen")
    a.add_argument("--relays", default="config/tracer-relays.txt"); a.add_argument("--count", type=int, default=4)
    a.add_argument("--seconds", type=int, default=3600); a.add_argument("--out", required=True)
    a = sub.add_parser("agreement")
    a.add_argument("--log", required=True)
    a = sub.add_parser("check-live")
    a.add_argument("--log", required=True); a.add_argument("--min-covered", type=float, default=0.9)
    a.add_argument("--min-relays", type=int, default=1)
    a.add_argument("--min-seconds", type=int, default=3540)
    a = sub.add_parser("check-windows")
    a.add_argument("--method", choices=("req", "neg"), required=True); a.add_argument("--relays", type=int, default=20)
    a.add_argument("--families", type=int, default=5); a.add_argument("--hour", type=int, default=3600)
    a.add_argument("--fresh", type=int, default=900); a.add_argument("--wait", type=int, default=3600)
    a.add_argument("--run", default=os.environ.get("RUN_LOG", "/data/staging/run-65m")); a.add_argument("--in-run", action="store_true")
    a.add_argument("--bytes-per-id", type=float, default=0); a.add_argument("--need-strfry", action="store_true")
    a = sub.add_parser("refusal")
    a.add_argument("--samples", required=True); a.add_argument("--share", type=float, default=0.10)
    a.add_argument("--relays", type=float, default=0.05)
    a = sub.add_parser("check-states")
    a.add_argument("--run", default=os.environ.get("RUN_LOG", "/data/staging/run-65m"))
    sub.add_parser("software")
    sub.add_parser("self-test")
    opt = ap.parse_args()
    def software(_):
        urls = [u.strip() for u in sys.stdin if u.strip()]
        fams = families(urls)
        print("\n".join("%s  %s" % (u, fams[norm(u)]) for u in urls))
    {"listen": listen, "agreement": check_agreement, "check-live": check_live, "check-windows": check_windows, "refusal": refusal, "check-states": check_states,
     "software": software,
     "self-test": lambda _: self_test()}[opt.what](opt)

if __name__ == "__main__":
    main()
