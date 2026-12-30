#!/usr/bin/env python3
"""The samples of a run (tests/acceptance/run.sh), judged by the pass values of docs/EXIT.md. No BigBrotr code.

  samples.py judge RUN START SECONDS TOML   the samples of RUN: START in Unix ms, the bigbrotr.toml of the installation
  samples.py alerts RUN FLOW                each alert of the run has a fix; FLOW is docs/spec/flow.md, with the rules
  samples.py destinations ROLE PID          "<role> <address>" of each connection that PID's network opened, now
  samples.py outbound RUN                   each destination of RUN/outbound.tsv is one that RUN/known.tsv names
  samples.py self-test

RUN/status.jsonl, one object a minute; a value that could not be read is null:
  t (Unix s), free, guard (disk.free_bytes and disk.history_guard_bytes of status/1), df, size (the volume, from the
  host), part (the largest partition of a record table), dedupe, repeated (the two shares of ingest), history, done,
  wanted (the history work), neck (the bottleneck), hb, ht (history bytes received, and when in Unix ms), rx (all bytes
  that reached collect), mem (its cgroup), cold (cold bytes), collect, census (connections opened), alerts ({name, fix})
RUN/credit.tsv: "<Unix s> <tick, Unix ms> <credit> <cap>", the governor row, read every 2 s
RUN/outbound.tsv: "<role> <address>"; RUN/known.tsv: "<role> <address or network> <what it is>", role * for all
"""
import ipaddress, json, os, re, statistics, sys, tomllib

HOUR, DAY = 3600, 86400
# The stages of `status collect` (docs/spec/flow.md#status); `none` and `bandwidth` name no stage.
STAGES = {"sockets", "hosts", "permits", "admission", "dedupe", "writer", "chain", "engine", "wanted", "derived"}
UNITS = {"B": 1, "KB": 1e3, "MB": 1e6, "GB": 1e9, "TB": 1e12, "KiB": 2**10, "MiB": 2**20, "GiB": 2**30, "TiB": 2**40}


def size(text):
    m = re.fullmatch(r"([0-9]+(?:\.[0-9]+)?) ?([KMGT]i?B|B)", text)
    if not m:
        raise ValueError("cannot read %r as a size" % text)
    return float(m[1]) * UNITS[m[2]]


def cover(rows, start, seconds):
    """One sample each minute of the run."""
    ts = [r["t"] for r in rows]
    if not ts or ts[0] > start + 60 or ts[-1] < start + seconds - 60:
        return ["the samples do not cover the run: %d, from +%s s to +%s s" % (
            len(ts), ts[0] - start if ts else "-", ts[-1] - start if ts else "-")]
    return ["no sample from +%d s to +%d s" % (a - start, b - start) for a, b in zip(ts, ts[1:]) if b - a > 90]


def shares(rows):
    """Copies resolved in RAM at least 99%, repeated bodies at most 1%, in every sample."""
    return ["at %d: copies resolved in RAM %s, repeated bodies %s" % (r["t"], r["dedupe"], r["repeated"]) for r in rows
            if r["dedupe"] is None or r["repeated"] is None or r["dedupe"] < 0.99 or r["repeated"] > 0.01]


def disk(rows, minimum):
    """Free disk above the history guard, in status/1 and by df, against the guard of status/1 and our own: 5/3 of
    disk_free_min (docs/spec/flow.md#disk)."""
    bad = []
    for r in rows:
        least = None
        if minimum == "auto":
            least = None if r["part"] is None else max(10e9, 1.2 * r["part"])
        elif minimum.endswith("%"):
            least = None if r["size"] is None else float(minimum[:-1]) / 100 * r["size"]
        else:
            least = 0 if minimum == "0" else size(minimum)
        if None in (least, r["free"], r["df"], r["guard"]) or min(r["free"], r["df"]) <= max(least * 5 / 3, r["guard"]):
            bad.append("at %d: free %s, df %s, guard %s, disk_free_min %s" % (r["t"], r["free"], r["df"], r["guard"], least))
    return bad


def history(rows, rate):
    """While history work is left, 90% of the bandwidth or a stage named, in each minute; and never more history bytes
    than collect received."""
    bad = []
    def left(r):
        if None in (r["history"], r["done"], r["wanted"]) or r["neck"] in (None, ""):
            return None
        return r["done"] < r["history"] or r["wanted"] > 0
    for a, b in zip(rows, rows[1:]):
        at = "from %d to %d" % (a["t"], b["t"])
        if None in (left(a), left(b)):
            bad.append(at + ": a sample has no history work or no bottleneck")
            continue
        if None in (a["hb"], b["hb"], a["rx"], b["rx"]) or b["ht"] <= a["ht"]:
            bad.append(at + ": the bytes of collect could not be read")
            continue
        got, wire = b["hb"] - a["hb"], b["rx"] - a["rx"]
        if got > wire:
            bad.append("%s: %d history bytes, and only %d bytes reached collect" % (at, got, wire))
        ends = [r for r in (a, b) if left(r)]
        mean = got * 1000 / (b["ht"] - a["ht"])
        if ends and mean < 0.9 * rate and any(r["neck"] not in STAGES for r in ends):
            bad.append("%s: history at %.2f of %.2f MB/s, and the bottleneck is %s" % (
                at, mean / 1e6, rate / 1e6, "/".join(r["neck"] for r in ends)))
    return bad


def credit(ticks, start, seconds):
    """Credit settles within 5 min inside 25% (docs/spec/flow.md#credit-settles): (faults, the largest spread)."""
    bad, worst = [], 0.0
    hole = 15 if seconds < DAY else 60   # a tick is every 10 s; in a run of days a late one is no fault of the credit
    for w in range(start, start + seconds - 300, HOUR):
        lo, hi = w + 300, min(w + HOUR, start + seconds)
        inside = [(t, c) for t, c in ticks if lo <= t < hi]
        ends = [lo] + [t for t, _ in inside] + [hi]
        bad += ["no governor tick from +%d s to +%d s" % (a - start, b - start) for a, b in zip(ends, ends[1:]) if b - a > hole]
        if not inside:
            continue
        middle = statistics.median(c for _, c in inside)
        far = max(abs(c - middle) for _, c in inside)
        spread = far / middle if middle else (float("inf") if far else 0.0)
        worst = max(worst, spread)
        if spread > 0.25:
            bad.append("the hour from +%d s: a credit %.0f%% from its median" % (w - start, 100 * spread))
    return bad, worst


def memory(rows, seconds):
    """From 6 h the last hour at most 1.1 x hour 3; from 7 days also day 7 at most 1.1 x day 2: (faults, text)."""
    if seconds < 6 * HOUR:
        return [], "not judged under 6 h"
    t0, last = rows[0]["t"], rows[-1]["t"]
    def mean(a, b):
        xs = [r["mem"] for r in rows if a <= r["t"] < b and r["mem"] is not None]
        return statistics.fmean(xs) if xs else None
    pairs = [("hour 3", mean(t0 + 2 * HOUR, t0 + 3 * HOUR), "the last hour", mean(last - HOUR + 1, last + 1))]
    if seconds >= 7 * DAY:
        pairs.append(("day 2", mean(t0 + DAY, t0 + 2 * DAY), "day 7", mean(t0 + 6 * DAY, t0 + 7 * DAY)))
    bad, text = [], []
    for a, x, b, y in pairs:
        if x is None or y is None:
            bad.append("no memory sample in %s or in %s" % (a, b))
            continue
        text.append("%s %.0f MB, %s %.0f MB (%.2f)" % (a, x / 1e6, b, y / 1e6, y / x))
        if y > 1.1 * x:
            bad.append("%s over 1.1 x %s" % (b, a))
    return bad, " · ".join(text)


def opened(rows):
    """The growth of the two counters of connections; a counter that falls started again from 0."""
    total = 0
    for k in ("collect", "census"):
        xs = [r[k] for r in rows if r[k] is not None]
        total += sum(b - a if b >= a else b for a, b in zip(xs, xs[1:]))
    return total


def verdict(what, bad, text=""):
    print("%s: %s%s" % (what, "%d faults" % len(bad) if bad else "ok", " · " + text if text else ""))
    for line in bad[:5]:
        print("  " + line)
    return not bad


def judge(run, start_ms, seconds, toml):
    start = start_ms // 1000
    with open(toml, "rb") as f:
        resources = tomllib.load(f).get("resources", {})
    rate = resources.get("bandwidth", "5MB/s")
    if rate == "0":
        sys.exit("samples: bandwidth = \"0\" in %s: history has no rate to be judged against" % toml)
    with open(os.path.join(run, "status.jsonl")) as f:
        rows = [r for r in map(json.loads, f) if r["t"] >= start]
    ticks = {}
    with open(os.path.join(run, "credit.tsv")) as f:
        for line in f:
            x = line.split()
            if len(x) == 4 and all(v.lstrip("-").isdigit() for v in x):
                ticks[int(x[1]) / 1000] = int(x[2])
    ok = verdict("samples", cover(rows, start, seconds), "%d" % len(rows))
    if not rows:
        return False
    ok &= verdict("shares", shares(rows), "copies resolved in RAM at least %s, repeated bodies at most %s" % (
        min((r["dedupe"] for r in rows if r["dedupe"] is not None), default=None),
        max((r["repeated"] for r in rows if r["repeated"] is not None), default=None)))
    ok &= verdict("free disk", disk(rows, resources.get("disk_free_min", "auto")))
    ok &= verdict("history", history(rows, size(rate.removesuffix("/s"))))
    bad, worst = credit(sorted(ticks.items()), start, seconds)
    ok &= verdict("credit", bad, "largest distance from the median %.0f%%" % (100 * worst))
    bad, text = memory(rows, seconds)
    ok &= verdict("memory of collect", bad, text)
    cold = max((r["cold"] for r in rows if r["cold"] is not None), default=0)
    ok &= verdict("cold months", [] if cold > 0 else ["no sample has a cold byte: the run did not write a cold month"],
                  "at most %d bytes" % cold)
    print("connections opened by collect and census: %d" % opened(rows))
    return ok


def alerts(run, flow):
    """Each alert that fired has a fix, from a sample or from the table of the rules."""
    with open(os.path.join(run, "status.jsonl")) as f:
        rows = [json.loads(line) for line in f]
    with open(flow) as f:
        text = f.read()
    rules = {}
    for line in text[text.index("| Alert | Severity |"):].splitlines()[2:]:
        if not line.startswith("|"):
            break
        cells = [c.strip() for c in re.split(r"(?<!\\)\|", line)[1:-1]]
        rules[cells[0].strip("`")] = cells[4]
    bad, fired = [], {}
    for r in rows:
        for a in r["alerts"]:
            if not a["fix"]:
                bad.append("status/1 showed %s with no fix" % a["name"])
            fired.setdefault(a["name"], " ; ".join(a["fix"] or []))
    with open(os.path.join(run, "alert_state.end")) as f:
        for line in f:
            fired.setdefault(line.split()[0], "")
    for name, fix in sorted(fired.items()):
        fix = fix or rules.get(name, "")
        if not fix:
            bad.append("%s fired and has no fix, in no sample and in no rule" % name)
        print("fired (say its cause): %s · fix: %s" % (name, fix))
    if "HistoryCreditZero" in fired:
        try:
            with open(os.path.join(run, "credit.txt")) as f:
                print(f.read())
        except OSError:
            bad.append("HistoryCreditZero fired, and no sample took the text of `status history`")
    return verdict("alerts", bad, "%d fired" % len(fired))


def remote(table, ports=None):
    """The far addresses of /proc/<pid>/net/{tcp,udp}{,6}, but of the connections that came in: those to a port that
    this network listens on."""
    rows = [line.split() for line in table.splitlines()[1:]]
    listening = {r[1].split(":")[1] for r in rows if r[3] == "0A"} | (ports or set())
    out = set()
    for r in rows:
        (_, near), (far, port) = r[1].split(":"), r[2].split(":")
        if port == "0000" or near in listening:
            continue
        words = [bytes.fromhex(far[i:i + 8])[::-1] for i in range(0, len(far), 8)]
        out.add(str(ipaddress.ip_address(b"".join(words))))
    return out, listening


def destinations(role, pid):
    ports = set()
    tables = []
    for name in ("tcp", "tcp6", "udp", "udp6"):
        with open("/proc/%d/net/%s" % (int(pid), name)) as f:
            tables.append(f.read())
    for table in tables[:2]:
        ports |= remote(table)[1]
    for table in tables:
        for a in sorted(remote(table, ports)[0]):
            print(role, a)


def strangers(seen, known):
    nets = [(role, ipaddress.ip_network(a)) for role, a in known]
    single = {(role, n.network_address) for role, n in nets if n.num_addresses == 1}
    wide = [(role, n) for role, n in nets if n.num_addresses > 1]
    bad = []
    for role, a in sorted(seen):
        ip = ipaddress.ip_address(a)
        ip = getattr(ip, "ipv4_mapped", None) or ip
        if ip.is_loopback or ip.is_unspecified or (role, ip) in single or ("*", ip) in single:
            continue
        if not any(r in (role, "*") and ip.version == n.version and ip in n for r, n in wide):
            bad.append("%s reached %s, which nothing names" % (role, ip))
    return bad


def outbound(run):
    def read(name):
        with open(os.path.join(run, name)) as f:
            return {tuple(line.split()[:2]) for line in f if line.strip()}
    seen = read("outbound.tsv")
    if not seen:
        sys.exit("samples: outbound.tsv is empty: no destination was read")
    return verdict("destinations", strangers(seen, read("known.tsv")), "%d" % len(seen))


def self_test():
    def run(seconds=3900, start=1000, **change):
        rows = []
        for i in range(seconds // 60):
            r = {"t": start + 60 * i, "free": 9e11, "guard": 3e11, "df": 9e11, "size": 1e12, "part": 1e10, "dedupe": 0.995,
                 "repeated": 0.001, "history": 10, "done": 5, "wanted": 0, "neck": "bandwidth", "hb": 300e6 * i,
                 "ht": 1000 * (start + 60 * i), "rx": 400e6 * i, "mem": 1e9, "cold": 1, "collect": i, "census": 0, "alerts": []}
            r.update({k: v(i) if callable(v) else v for k, v in change.items()})
            rows.append(r)
        return rows
    ticks = lambda f, seconds=3900: [(1000 + t, f(t)) for t in range(0, seconds, 10)]
    good = run()
    assert not cover(good, 1000, 3900) and cover(good[2:], 1000, 3900) and cover(good[:-1], 1000, 3900)
    assert len(cover(good[:5] + good[7:], 1000, 3900)) == 1, "a minute without a sample"
    assert not shares(good) and len(shares(run(dedupe=lambda i: None if i == 3 else 0.99))) == 1
    assert len(shares(run(repeated=lambda i: 0.011 if i == 4 else 0))) == 1
    assert not disk(good, "auto") and not disk(good, "0") and not disk(good, "200GB") and not disk(good, "50%")
    assert disk(good, "550GB") and disk(good, "60%") and disk(run(part=5e11), "auto") and disk(run(df=2e11), "0")
    assert len(disk(run(df=lambda i: None if i == 0 else 9e11), "0")) == 1, "a sample with no value"
    assert not history(good, 5e6) and len(history(good, 6e6)) == 64, "work left, under 90%, no stage"
    assert not history(run(neck="permits"), 6e6) and not history(run(done=10), 6e6)
    assert len(history(run(done=lambda i: 5 if i == 9 else 10), 6e6)) == 2, "work left at one end is judged"
    assert len(history(run(neck=lambda i: "permits" if i else "none"), 6e6)) == 1, "a stage at each end with work"
    assert len(history(run(hb=lambda i: None if i == 9 else 300e6 * i), 5e6)) == 2
    assert len(history(run(rx=lambda i: 100e6 * i), 5e6)) == 64, "history bytes that never came over the wire"
    assert credit(ticks(lambda t: 100), 1000, 3900) == ([], 0.0)
    assert credit(ticks(lambda t: 900 if t < 300 else 100 + t % 20), 1000, 3900)[1] < 0.25
    assert len(credit(ticks(lambda t: 100 if t != 2000 else 130), 1000, 3900)[0]) == 1
    assert len(credit(ticks(lambda t: 0 if t != 2000 else 1), 1000, 3900)[0]) == 1, "a median of 0"
    late = [x for x in ticks(lambda t: 100) if not 1000 + 600 < x[0] < 1000 + 640]
    assert len(credit(late, 1000, 3900)[0]) == 1 and credit(ticks(lambda t: 100)[:200], 1000, 3900)[0]
    assert not credit([x for x in ticks(lambda t: 100, DAY) if not 1600 < x[0] < 1640], 1000, DAY)[0]
    assert not memory(good, 3900)[0] and not memory(run(6 * HOUR), 6 * HOUR)[0]
    assert memory(run(6 * HOUR, mem=lambda i: 1e9 if i < 300 else 1.2e9), 6 * HOUR)[0]
    assert memory(run(6 * HOUR, mem=None), 6 * HOUR)[0]
    # Day 7 against day 2, while hour 3 and the last hour are the same.
    grows = run(7 * DAY, mem=lambda i: 1.3e9 if 8640 <= i < 10000 else 1e9)
    assert len(memory(grows, 7 * DAY)[0]) == 1 and not memory(run(7 * DAY), 7 * DAY)[0]
    assert opened(run(collect=lambda i: i if i < 30 else i - 30)) == 29 + 34
    known = [("collect", "192.0.2.1"), ("*", "172.18.0.0/16"), ("census", "2001:db8::1")]
    assert not strangers({("collect", "192.0.2.1"), ("serve", "172.18.0.3"), ("collect", "::ffff:192.0.2.1"),
                          ("serve", "127.0.0.11"), ("census", "2001:db8::1")}, known)
    assert len(strangers({("serve", "192.0.2.1"), ("collect", "2001:db8::1")}, known)) == 2, "a role has its own list"
    table = ("  sl  local_address rem_address   st\n"
             "   0: 020012AC:1F90 00000000:0000 0A\n   1: 020012AC:1F90 0100007F:1234 01\n"
             "   2: 020012AC:D431 010200C0:01BB 06\n")
    assert remote(table)[0] == {"192.0.2.1"}, "a client that came in is no destination"
    assert remote("head\n 0: 0:1 B80D0120000000000000000001000000:01BB 01\n")[0] == {"2001:db8::1"}
    print("samples self-test ok")


if __name__ == "__main__":
    what, args = (sys.argv + [""])[1], sys.argv[2:]
    if what == "self-test":
        self_test()
    elif what == "judge" and len(args) == 4:
        sys.exit(not judge(args[0], int(args[1]), int(args[2]), args[3]))
    elif what == "alerts" and len(args) == 2:
        sys.exit(not alerts(*args))
    elif what == "destinations" and len(args) == 2:
        destinations(*args)
    elif what == "outbound" and len(args) == 1:
        sys.exit(not outbound(*args))
    else:
        sys.exit(__doc__)
