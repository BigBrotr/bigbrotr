"""The data of every chart that tools/charts.py draws, keyed by chart NAME.

Each entry of CHARTS is a dict with:
    form   the drawing function in charts.py (arrival, health, series, columns, coverage,
           hist, overlap, meter, sparks, state, rounds, palette-…)
    src    the bb.* view(s) the figure reads, for the source line
    asof   the "as of" time of the source line (UTC)
    data   the values (form-specific; see the existing entries)

All numbers here are mockups unless an entry says measured. They tell the one story of the brief:
"now" is 2027-06-03 09:14:03 UTC, the installation started on 2027-05-12, the event is
5c8e04b7…, the relay is relay.damus.io.

To add a chart: copy an entry of the same form, change the NAME and the data, then write
<!-- chart:NAME --><!-- /chart:NAME --> in a page and run `python3 tools/charts.py`.
"""
import math
import random
from datetime import datetime, timedelta, timezone

UTC = timezone.utc
NOW = datetime(2027, 6, 3, 9, 14, 3, tzinfo=UTC)
ASOF = datetime(2027, 6, 3, 9, 14, 3, tzinfo=UTC)          # epoch 961,430 acknowledged at 09:14:03.104 UTC
START = datetime(2027, 5, 12, 14, 20, tzinfo=UTC)          # the installation started here

ONION = "ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion"


def t(s):
    """'2027-06-03 09:11:40.418' -> aware datetime (UTC)."""
    fmt = "%Y-%m-%d %H:%M:%S.%f" if "." in s else ("%Y-%m-%d %H:%M:%S" if s.count(":") == 2 else "%Y-%m-%d %H:%M")
    return datetime.strptime(s, fmt).replace(tzinfo=UTC)


# ---------------------------------------------------------------- the event and its provenance
EVENT_FIRST = t("2027-06-03 09:11:40.418")
ARRIVAL_EVENT = {
    "first_seen": EVENT_FIRST,
    "created_at": t("2027-06-03 09:11:40"),
    # (relay, presence, method, offset in seconds from the first sighting, note)
    "rows": [
        ("relay.damus.io", "served", "live", 0.000, None),
        ("nos.lol", "served", "live", 0.612, None),
        ("relay.primal.net", "served", "live", 0.904, None),
        ("nostr.wine", "served", "live", 2.310, None),
        ("relay.snort.social", "served", "req", 11.08, None),
        (ONION, "served", "live", 11.90, None),
        ("offchain.pub", "announced", "neg", 96.0, "in a neg set only, not served"),
        ("nostr.mom", "absent", None, None, "req session 9121877, window 09:05:00 to 09:13:00, ended ok without it"),
        ("relay.nostr.bg", "unknown", None, None, "not_asked: no session covers 09:11:40 (down since 2027-06-01 08:20 UTC)"),
    ],
}

# ---------------------------------------------------------------- the relay: 30 days of checks
DAYS30 = [datetime(2027, 5, 5, tzinfo=UTC) + timedelta(days=i) for i in range(30)]   # 05-05 … 06-03
CHECKS = ["open", "read", "write_stored", "nip11", "http", "dns", "tls"]
HOST_CHECKS = {"dns", "tls"}


def _health():
    """Per check and per day: counts of rounds by result, the unknown spans, and the latency."""
    rounds_per_day = {"open": 288, "read": 288, "write_stored": 288, "nip11": 24, "http": 24, "dns": 24, "tls": 24}
    cells = {}
    for c in CHECKS:
        row = []
        for d in DAYS30:
            n = rounds_per_day[c]
            day_end = d + timedelta(days=1)
            if day_end <= START:
                row.append({"ok": 0, "fail": 0, "skip": 0, "unknown": n, "spans": [(0, 24)], "reason": "not recorded",
                            "noround": n, "why": "no round: before the start, 2027-05-12 14:20 UTC"})
                continue
            cell = {"ok": n, "fail": 0, "skip": 0, "unknown": 0, "spans": [], "reason": None}
            lead = 0.0
            if d < START:                                   # the first day: from 14:20 only
                lead = (START - d).total_seconds() / 3600
                cell["ok"] = n - int(n * lead / 24) - 1    # the first round is one step after the start
                cell["unknown"] = n - cell["ok"]
                cell["spans"].append((0, lead))
                cell["reason"] = "not recorded"
                cell["noround"] = cell["unknown"]           # a slot before the start is not a round
                cell["why"] = "no round before 14:20 UTC: the start"
            if d.date() == NOW.date():                     # today: until now only
                part = (NOW - d).total_seconds() / 3600
                cell["ok"] = int(n * part / 24) + 1          # the round at 00:00 counts
                cell["until"] = part
                # host restart: no role ran from 02:40 to 03:25, so those rounds are unknown, hatched in place
                lost = max(1, round(n * 0.75 / 24))
                cell["ok"] -= lost
                cell["unknown"] += lost
                cell["spans"].append((2 + 40 / 60, 3 + 25 / 60))
                cell["reason"] = "not recorded"
                cell["why"] = "02:40 to 03:25 UTC: the host restarted, the census did not run"
            if c == "write_stored":
                cell["skip"], cell["ok"], cell["unknown"] = cell["ok"], 0, cell["unknown"]
                cell["reason"] = cell["reason"] or "off"
            if d.day == 20 and d.month == 5:               # the census had no network 02:00-06:00
                lost = n * 4 // 24
                if c == "write_stored":
                    cell["skip"] -= lost
                else:
                    cell["ok"] -= lost
                cell["unknown"] += lost
                cell["spans"].append((2, 6))
                cell["reason"] = "local_network"
            if d.day == 27 and d.month == 5 and c in ("open", "read"):
                f = 2                                      # 14:10 and 14:15: 2 failed rounds; flaky from 14:10, active again at 14:20
                cell["ok"] -= f
                if c == "open":
                    cell["fail"] = f
                    cell["reason"] = "timeout"
                else:                                      # read does not run when open failed in the same round
                    cell["skip"] = f
                    cell["reason"] = "not_reached"
            row.append(cell)
        cells[c] = row
    # rtt of the open check, per day: median and p95 in seconds (None = no rounds)
    rnd = random.Random(7)
    p50, p95 = [], []
    for d in DAYS30:
        if d + timedelta(days=1) <= START:
            p50.append(None)
            p95.append(None)
            continue
        a = 0.084 + rnd.uniform(-0.006, 0.008)
        b = 0.152 + rnd.uniform(-0.012, 0.020)
        if d.day == 27 and d.month == 5:
            a, b = 0.118, 0.641
        if d.day == 20 and d.month == 5:
            b += 0.010
        p50.append(round(a, 3))
        p95.append(round(b, 3))
    p50[-1], p95[-1] = 0.088, 0.164
    return {"days": DAYS30, "checks": CHECKS, "host": HOST_CHECKS, "cells": cells, "p50": p50, "p95": p95,
            "skip_reason": {"write_stored": "off"},
            "relay": "relay.damus.io", "now": NOW}


HEALTH_RELAY = _health()


def _rounds(day, h0, h1, step_min):
    """One check per row, one cell per round, for a part of one day."""
    out = {"day": day, "h0": h0, "h1": h1, "step": step_min, "checks": ["open", "read", "nip11", "dns", "tls"], "cells": {}}
    n = int((h1 - h0) * 60 / step_min)
    for c in out["checks"]:
        row = []
        for i in range(n):
            minute = h0 * 60 + i * step_min
            res = "ok"
            if c in ("nip11", "dns", "tls") and minute % 60 != 0:
                res = None                                   # these checks run once an hour: no round here
            if day.day == 20 and 120 <= minute < 360 and res:
                res = "unknown"
            if day.day == 27 and c == "open" and minute in (850, 855):
                res = "fail"
            if day.day == 27 and c == "read" and minute in (850, 855):
                res = "skip"
            row.append(res)
        out["cells"][c] = row
    return out


ROUNDS_0527 = _rounds(datetime(2027, 5, 27, tzinfo=UTC), 12, 18, 5)
ROUNDS_0520 = _rounds(datetime(2027, 5, 20, tzinfo=UTC), 0, 8, 5)


# ---------------------------------------------------------------- sightings per second, 24 h
GAP = (t("2027-06-03 02:40"), t("2027-06-03 03:25"), "not recorded: collect stopped (host restart)")


def _shape():
    """The total shape of 24 h (5 min points), ending on 510 per second; None inside the gap."""
    rnd = random.Random(11)
    end = t("2027-06-03 09:10")
    pts = []
    for i in range(288):
        ts = end - timedelta(minutes=5 * (287 - i))
        h = ts.hour + ts.minute / 60
        v = 15800 + 3300 * math.cos(2 * math.pi * (h - 15) / 24) + rnd.gauss(0, 380)
        pts.append([ts, v])
    for k in range(36):
        w = (k + 1) / 36
        pts[-36 + k][1] += (18400 - pts[-1][1]) * w * w
    pts[-1][1] = 18400
    # 9.9 M events a day at 4.46 relays each: about 510 sightings per second; keep the shape, end on 510
    scale = 510 / 18400
    return [(ts, None if GAP[0] <= ts < GAP[1] else v * scale) for ts, v in pts]


SHARE = {"live": 420 / 510, "req": 76 / 510, "neg": 14 / 510}


def _split(points):
    """Sightings per second by method. Each method is a whole number; the total is their sum."""
    out = {m: [] for m in SHARE}
    rnd = random.Random(5)
    for ts, v in points:
        for m, s in SHARE.items():
            if v is None:
                out[m].append((ts, None))
            else:
                jitter = 1 + rnd.gauss(0, 0.05 if m == "live" else 0.12)
                out[m].append((ts, int(round(v * s * jitter))))
    last = {"live": 420, "req": 76, "neg": 14}
    for m in out:
        out[m][-1] = (out[m][-1][0], last[m])
    return out


RATE_METHOD = _split(_shape())
# the total at each point is the sum of the three methods (510 = 420 + 76 + 14 at the end)
RATE = [(ts, None if v is None else v + RATE_METHOD["req"][i][1] + RATE_METHOD["neg"][i][1])
        for i, (ts, v) in enumerate(RATE_METHOD["live"])]
assert RATE[-1][1] == 510


# ---------------------------------------------------------------- events per insert day
def _ins():
    rnd = random.Random(3)
    days, vals = [], []
    d = datetime(2027, 5, 12, tzinfo=UTC)
    while d.date() <= NOW.date():
        days.append(d)
        vals.append(int(9_900_000 + rnd.gauss(0, 420_000)))
        d += timedelta(days=1)
    vals[0] = 3_941_206            # started at 14:20
    vals[-1] = 3_712_408           # until 09:14
    vals[8] = 11_384_920          # 05-20: a busy day
    return {"days": days, "values": vals, "partial_first": "from 14:20 UTC", "partial_last": "until 09:14 UTC"}


INS = _ins()

# ---------------------------------------------------------------- coverage of the event's relays, 7 days
C0, C1 = t("2027-05-27 09:14"), NOW


RESTART = GAP[:2]          # host restart: collect stopped at 02:40, roles run again from 03:25; no session on any relay


def _cov():
    """Sessions of the relays of the event, 7 days, on the created_at axis. A live band is the time the live session
    was open. A req or neg band is the created_at window that history sessions asked for: each ran for seconds or
    minutes, and consecutive windows of one relay are drawn as one band ("req windows"). Every session that ran
    at 02:40 on 06-03 ended there (host restart); none ran until 03:25."""
    E = t("2027-06-03 09:11:40")
    r0, r1 = RESTART
    rows = [
        ("relay.damus.io", [("live", C0, t("2027-05-30 03:10"), "interrupted"),
                            ("live", t("2027-05-30 03:14"), r0, "interrupted"),     # session 7,611,277
                            ("live", r1, C1, "open"),                                # session 9,100,331
                            ("neg", t("2027-06-03 08:00"), t("2027-06-03 09:00"), "ok")]),   # session 9120612, ran 09:01:02 to 09:01:09
        ("nos.lol", [("live", C0, r0, "interrupted"), ("live", r1, C1, "open")]),
        ("relay.primal.net", [("live", C0, t("2027-06-01 12:00"), "interrupted"), ("req", t("2027-06-01 12:00"), t("2027-06-01 12:40"), "ok"),
                              ("live", t("2027-06-01 12:40"), r0, "interrupted"), ("live", r1, C1, "open")]),
        ("nostr.wine", [("live", C0, r0, "interrupted"), ("live", r1, C1, "open")]),
        ("relay.snort.social", [("req", C0, r0, "interrupted", "req windows"), ("req", r1, t("2027-06-03 09:13"), "ok", "req windows")]),
        ("offchain.pub", [("neg", C0, t("2027-05-31 06:00"), "refused", "neg windows"),
                          ("neg", t("2027-05-31 07:00"), r0, "interrupted", "neg windows"),
                          ("neg", r1, t("2027-06-03 09:13"), "ok", "neg windows")]),
        ("nostr.mom", [("live", C0, r0, "interrupted"), ("live", r1, t("2027-06-03 08:58"), "interrupted"),
                       ("req", t("2027-06-03 09:05"), t("2027-06-03 09:13"), "ok")]),           # session 9121877
        ("relay.nostr.bg", [("live", C0, t("2027-06-01 08:20"), "interrupted")]),               # down since 06-01 08:20
        (ONION, [("live", C0, t("2027-05-29 18:00"), "interrupted"), ("live", t("2027-05-29 21:30"), r0, "interrupted"),
                 ("live", r1, C1, "open")]),
    ]
    # a gap shorter than 1 h is drawn at least 3 px wide and named once under the chart
    return {"t0": C0, "t1": C1, "event": E, "rows": rows, "short_gap": timedelta(hours=1), "min_gap_px": 3}


COVERAGE = _cov()

# ---------------------------------------------------------------- distributions
RELAYS_PER_EVENT = {
    "bins": ["1", "2", "3–4", "5–8", "9–16", "17–32", "33–64", "65+"],
    "share": [0.410, 0.186, 0.160, 0.126, 0.074, 0.034, 0.009, 0.001],
    "total": 216_317_536,          # events stored: the sum of the insert-day columns
    "mean": 4.46, "median": 2,
}


def _rtt():
    rnd = random.Random(19)
    clear = sorted(math.exp(rnd.gauss(math.log(0.182), 0.62)) for _ in range(1462))
    tor = sorted(math.exp(rnd.gauss(math.log(1.94), 0.42)) for _ in range(41))
    return {"clearnet": clear, "tor": tor}


RTT = _rtt()

# ---------------------------------------------------------------- overlap of the top relays
def _overlap():
    """One table of intersections (events on both relays, since the start) gives every share: share(i, j) = |i and j| / N_i,
    so the two shares of one pair and the counts beside them agree. The rows are in the order of N, the events of each
    relay. Provenance was off from 05-18 10:00 to 05-22 16:30, so 17.5 of the 21.8 days hold sightings: N is the mean
    per day of SPARK_CELLS times 17.5."""
    relays = ["relay.damus.io", "nos.lol", "relay.primal.net", "relay.snort.social", "offchain.pub", "nostr.wine"]
    N = [31_405_812, 26_851_507, 25_993_236, 12_277_644, 7_909_511, 6_143_580]
    both = {(0, 1): 19_326_118, (0, 2): 17_964_207, (0, 3): 10_101_376, (0, 4): 4_652_085, (0, 5): 5_686_013,
            (1, 2): 17_538_092, (1, 3): 9_355_871, (1, 4): 4_374_902, (1, 5): 5_394_420,
            (2, 3): 9_077_160, (2, 4): 4_131_758, (2, 5): 5_219_541,
            (3, 4): 2_809_301, (3, 5): 3_566_108,
            (4, 5): 1_802_413}
    share = [[None if r == c else round(both[(min(r, c), max(r, c))] / N[r], 3) for c in range(6)] for r in range(6)]
    for (a, b), v in both.items():
        assert v <= min(N[a], N[b])
    return {"relays": relays, "share": share, "sightings": N, "both": both, "window": "since 2027-05-12, 22 d"}


OVERLAP = _overlap()

# ---------------------------------------------------------------- small forms
SPARKS = [
    # relay, state, history method, sightings per day (M) for 14 days, 05-20 to 06-02 (None = not recorded: provenance was off
    # until 05-22 16:30, so 05-20 to 05-22 are None for every relay), sightings_24h
    # (None = no session in the window: the cell reads "no session", never 0). Five relays picked from the list, in its order:
    # by sightings_24h; no session sorts last.
    ("relay.damus.io", "active", "neg", [None, None, None, 1.69, 1.82, 1.77, 1.73, 1.80, 1.76, 1.84, 1.79, 1.81, 1.86, 1.88], 1_881_204),
    ("nos.lol", "active", "neg", [None, None, None, 1.48, 1.50, 1.47, 1.52, 1.49, 1.55, 1.51, 1.58, 1.56, 1.60, 1.61], 1_612_330),
    ("offchain.pub", "flaky", "neg", [None, None, None, 0.0, 0.0, 0.60, 0.57, 0.63, 0.59, 0.21, 0.55, 0.62, 0.60, 0.58], 580_442),
    ("nostr.wine", "active", "req", [None, None, None, 0.34, 0.36, 0.32, 0.35, 0.31, 0.33, 0.37, 0.36, 0.34, 0.38, 0.39], 391_006),
    ("relay.nostr.bg", "down", "neg", [None, None, None, 0.49, 0.51, 0.47, 0.44, 0.40, 0.36, 0.31, 0.29, 0.27, 0.09, None], None),
]

# one sparkline per table cell (the relays list): sightings per day, 14 days, 2027-05-20 to 2027-06-02 (the strip ends on
# the last whole day; "24 h" is the column beside it); None = not recorded. 05-20 to 05-22 on every relay: provenance
# was off until 05-22 16:30. The two tor relays had no session before their first collection: ...oxtrdevav....onion from
# 2027-05-25, ...ujzdegxd....onion from 2027-05-27. relay.nostr.bg: down since 2027-06-01 08:20 UTC.
SPARK_CELLS = {
    "spark-damus": [None, None, None, 1687000, 1821000, 1772000, 1723000, 1796000, 1760000, 1833000, 1784000, 1808000, 1857000, 1881000],
    "spark-nos-lol": [None, None, None, 1477000, 1498000, 1467000, 1519000, 1488000, 1550000, 1508000, 1581000, 1560000, 1602000, 1612000],
    "spark-primal": [None, None, None, 1442000, 1471000, 1422000, 1451000, 1491000, 1461000, 1501000, 1481000, 1521000, 1541000, 1541000],
    "spark-snort": [None, None, None, 693000, 712000, 674000, 702000, 664000, 721000, 693000, 712000, 735000, 702000, 702000],
    "spark-offchain": [None, None, None, 0, 0, 601000, 572000, 634000, 593000, 213000, 552000, 621000, 601000, 580000],
    "spark-wine": [None, None, None, 341000, 361000, 320000, 351000, 310000, 330000, 371000, 361000, 341000, 381000, 391000],
    "spark-mom": [None, None, None, 289000, 269000, 298000, 279000, 289000, 308000, 279000, 298000, 289000, 289000, 289000],
    "spark-onion": [None, None, None, None, None, 39000, 40000, 37000, 41000, 39000, 42000, 40000, 41000, 41000],
    "spark-ujzdeg": [None, None, None, None, None, None, None, 29000, 31000, 30000, 32000, 30000, 31000, 31000],
    "spark-nostr-bg": [None, None, None, 463000, 480000, 443000, 416000, 376000, 339000, 292000, 271000, 250000, 83000, None],
    "spark-purplepages": [None, None, None, 33000, 34000, 32000, 33000, 33000, 32000, 34000, 33000, 33000, 33000, 33000],
}
# Coverage is counted over the 2,104 collected relays (active, flaky, down: the relays the census checks).
# The sample event 5c8e04b7… is two minutes old: served 6, announced 1, absent 12, unknown 2,085.
# absent needs a history or audit session that ended ok over created_at; a live session proves arrival, not absence.
COLLECTED = 2104
COVER_SAMPLE = {"served": 6, "announced": 1, "absent": 12, "unknown": 2085,
                "reasons": {"not_asked": 2071, "refused": 9, "not_provable": 5}}
# The meter shows its three parts with an older event (kind 10002, created 2027-05-30). Provenance was off only from
# 2027-05-18 10:00 to 05-22 16:30 UTC, so every unknown here is not_asked.
METER_EID = "d2bac9a02acbd0386a265eb6040fc1df1bf03c4c1ec28d8510edbade9c8ee43d"
COVER_METER = {"served": 27, "absent": 1224, "unknown": 853, "reasons": {"not_asked": 853},
               "event": METER_EID, "kind": 10002, "created": "2027-05-30"}
assert sum(COVER_SAMPLE.get(k, 0) for k in ("served", "announced", "absent", "unknown")) == COLLECTED
assert sum(COVER_METER.get(k, 0) for k in ("served", "announced", "absent", "unknown")) == COLLECTED
assert sum(COVER_SAMPLE["reasons"].values()) == COVER_SAMPLE["unknown"]


def _small_series(gap):
    rnd = random.Random(23)
    pts = []
    for i in range(48):
        v = 160 + 40 * math.sin(i / 7) + rnd.gauss(0, 8)
        pts.append((i, None if gap and 20 <= i < 29 else max(0, int(v))))
    return pts


# ---------------------------------------------------------------- the states of the arrival chart and of the coverage bands
# Each state is a real chart from the same functions, with data that tells the same story as the rest.
def _first(relays_offsets):
    return [(r, "announced" if m == "neg" else "served", m, o, None) for r, m, o in relays_offsets]


ARRIVAL_ONE = {   # the sample event 0.5 s after its first sighting: one relay has it, nothing can be called absent yet
    "first_seen": EVENT_FIRST, "created_at": t("2027-06-03 09:11:40"),
    "rows": [("relay.damus.io", "served", "live", 0.0, None),
             ("2,103 more", "more", None, None, "unknown, not_asked: no history session has ended over 09:11:40 yet")],
    "caption": "One sighting: the sample event at 09:11:40.918 UTC, half a second after relay.damus.io had it. The scale ends at 1 s. "
               "The other 2,103 collected relays are one row that counts them: none is drawn as absent.",
}
DENSE_EID = "7504a2b0da67f5ac73e08bcdb3a77261dbff0bbb97799b2a0aa74006d6b71f33"
ARRIVAL_DENSE = {  # a relay list (kind 10002) on 64 relays: the first 10 rows by first sighting, then two rows that count the rest
    "first_seen": t("2027-06-03 07:40:05.231"), "created_at": t("2027-06-03 07:40:05"),
    "rows": _first([("relay.damus.io", "live", 0.0), ("relay.primal.net", "live", 0.311), ("nos.lol", "live", 0.524),
                    ("purplepag.es", "live", 0.880), ("nostr.wine", "live", 1.902), ("nostr.mom", "live", 3.415),
                    ("nostr-pub.wellorder.net", "live", 6.208), ("nostr.bitcoiner.social", "req", 9.760),
                    ("relay.snort.social", "req", 14.604), ("nostr.oxtr.dev", "import", 21.377),
                    ("offchain.pub", "neg", 37.150)])
            + [("53 more served", "more", None, None, "the last at +8 min 12 s; all 64 are in the JSON, by first sighting"),
               ("2,040 more", "more", None, None, "absent 31 · unknown 2,009 (not_asked)")],
    "caption": "Dense: a relay list (kind 10002) on 64 of 2,104 collected relays. The chart keeps the first 11 rows by first "
               "sighting; nostr.oxtr.dev has it from an `import` (the triangle). One row counts the other 53 relays that served it and "
               "gives the last offset; one row counts `absent` and `unknown`. Nothing is cut silently: the full list is in the JSON.",
}
ARRIVAL_SELECTED = dict(ARRIVAL_EVENT, sel="relay.snort.social",
                        caption="Selected by the URL (…/events/5c8e04b7…#relay.snort.social, :target): the row has the violet band "
                                "and a 2 px violet bar at its left end, before the relay name. Nothing else changes.")
ARRIVAL_FOCUS = dict(ARRIVAL_EVENT, focus="nostr.wine",
                     caption="Keyboard focus on the relay link of a row: the 2 px violet ring of every link, 2 px away from the "
                             "name. Tab goes from row to row in the order of the first sighting; Enter opens the relay.")
UNREC_EID = "9e4a07c1b3d58f26a0e91c7b4d23f68e5a1c9d0b7e2f4a36c8d15b09e7a3f2c4"
_UC = t("2027-05-19 22:04:11")
ARRIVAL_UNRECORDED = {   # an event that arrived while provenance was off
    "origin": "created", "created_at": _UC, "first_seen": None,
    "unrecorded": (0, (t("2027-05-22 16:30") - _UC).total_seconds(), "not recorded: provenance was off until 05-22 16:30 UTC"),
    "rows": [("relay.primal.net", "served", "req", (t("2027-05-23 03:12:44.100") - _UC).total_seconds(), None),
             ("nos.lol", "announced", "neg", (t("2027-05-24 11:40:02.551") - _UC).total_seconds(), None),
             ("2,102 more", "more", None, None, "absent 31 · unknown 2,071")],
    "caption": "Provenance off: the event arrived from 2027-05-18 10:00 to 05-22 16:30 UTC, when provenance was off. The time "
               "is hatched over every row and named once on a solid ground. The axis counts from created_at, because the "
               "first sighting is not known. The two rows are the sightings recorded after, a lower bound.",
}
ARRIVAL_INDEX = {"state": "index", "caption": "The id index is incomplete (it is being rebuilt, 62 %): the chart says \"Cannot say now\" "
                 "on a solid ground over the hatch. No row is drawn, because a missing row would read as \"not there\"."}
ARRIVAL_ERROR = {"state": "error", "caption": "An engine does not answer: no chart at all, only the notice with the address, the "
                 "time and the next step. A blank strip would read as \"no relay had it\"."}
ARRIVAL_EMPTY = {"state": "empty", "caption": "No relay collected yet, just after the first start: the census has not ended its "
                 "first round. The whole strip is hatched, because BigBrotr has not looked."}

_D = "relay.damus.io"
COV_NORMAL = {"t0": C0, "t1": C1, "event": t("2027-06-03 09:11:40"), "rows": [r for r in COVERAGE["rows"] if r[0] == _D],
              "caption": "Normal: live sessions of relay.damus.io for 7 days, a short break on 05-30, the restart gap, and the neg "
                         "window 08:00 to 09:00 of session 9120612. The event is served."}
COV_NOSESSION = {"t0": C0, "t1": C1, "event": t("2027-06-03 09:11:40"), "rows": [r for r in COVERAGE["rows"] if r[0] == "relay.nostr.bg"],
                 "caption": "A relay with no session: relay.nostr.bg is down since 2027-06-01 08:20 UTC. From there the row is hatched, "
                            "so the answer for the event is unknown (not_asked), not absent."}
COV_REFUSED = {"t0": t("2026-11-02 00:00"), "t1": t("2026-11-06 00:00"), "event": None,
               "rows": [(_D, [("neg", t("2026-11-02 00:00"), t("2026-11-03 00:00"), "ok", "neg windows"),
                              ("neg", t("2026-11-03 00:00"), t("2026-11-04 00:00"), "refused_size"),       # session 9,119,551
                              ("req", t("2026-11-03 14:00"), t("2026-11-03 22:00"), "open"),               # session 9,119,560, runs since 08:52:40
                              ("neg", t("2026-11-04 00:00"), t("2026-11-06 00:00"), "ok", "neg windows")])],
               "caption": "A refused session: the neg window of 2026-11-03 ended refused_size (red ring). It covers nothing, so it "
                          "is an outline over the hatch. A req session now asks for 14:00 to 22:00 of that day; it is still "
                          "open (grey half lens), so it proves nothing yet."}
COV_RESTART = {"t0": t("2027-06-03 00:00"), "t1": NOW, "event": t("2027-06-03 09:11:40"),
               "rows": [(_D, [("live", t("2027-05-30 03:14"), t("2027-06-03 02:40:09"), "interrupted"),
                              ("live", t("2027-06-03 03:25:31"), NOW, "open"),
                              ("neg", t("2027-06-03 08:00"), t("2027-06-03 09:00"), "ok")]),
                        ("nos.lol", [("live", C0, t("2027-06-03 02:40:09"), "interrupted"), ("live", t("2027-06-03 03:25:20"), NOW, "open")])],
               "caption": "The restart gap, 2027-06-03 from 00:00: collect stopped at 02:40:09 and the live sessions ended "
                          "interrupted (amber half lens). Nothing ran until 03:25, so that time is hatched on both rows."}


# ---------------------------------------------------------------- the registry
SRC_SIGHTING = ["bb.sighting"]
EID = "5c8e04b7f1d09a3c6e2b77a0c41f58d29be07a4416c3d85f0a1b2c3d4e5f6071"
DAMUS = "wss://relay.damus.io"
# the JSON link and the SQL of each source line, the same words as the blocks of the web pages
# ---------------------------------------------------------------- the forms of the reader's pages
def _cover():
    """Relays needed to see the events: the cumulative share after each relay, in the order of their events."""
    import math
    knots = [(1, .19), (5, .50), (41, .90), (612, .99), (2104, 1.0)]

    def share(r):
        for (r0, s0), (r1, s1) in zip(knots, knots[1:]):
            if r <= r1:
                f = (math.log(r) - math.log(r0)) / (math.log(r1) - math.log(r0))
                return s0 + (s1 - s0) * f
        return 1.0
    ranks = list(range(1, 61)) + list(range(80, 2104, 20)) + [612, 2104]
    return [(r, share(r)) for r in sorted(set(ranks))]


COVER = {"points": _cover(), "n": 2104, "marks": [(.5, 5), (.9, 41), (.99, 612)],
         "what": "Relays needed to see the events of 2027-05",
         "above": "share of the events of 2027-05 with a holder (%)",
         "below": "relays, in the order of their events; log scale · a step line: between two relays nothing was measured",
         "caption": "5 relays were seen holding half of the events, 41 holding 90 %, 612 holding 99 %. Restricted kinds are left out."}
_GM = [f"2026-{m:02d}" for m in range(6, 13)] + [f"2027-{m:02d}" for m in range(1, 6)]
GONE = {"months": _GM, "what": "Events gone, by cause, per audit month",
        "above": "events that a relay did not return when an audit asked again, by cause",
        "below": "audit month (UTC) · the causes make the whole: every event gone has one",
        "parts": [("retention", [41_200, 43_900, 44_100, 47_800, 49_300, 52_100, 53_400, 55_800, 58_100, 60_400, 61_900, 64_200]),
                  ("superseded", [28_400, 29_100, 30_800, 31_200, 33_900, 34_100, 36_800, 37_200, 39_100, 40_300, 41_800, 43_100]),
                  ("deleted", [9_100, 9_400, 9_800, 10_300, 10_900, 11_200, 11_800, 12_100, 12_900, 13_300, 13_800, 14_400]),
                  ("expired", [2_100, 2_300, 2_200, 2_600, 2_800, 2_900, 3_100, 3_300, 3_200, 3_600, 3_800, 4_100]),
                  ("not classifiable", [800, 760, 910, 880, 940, 1_020, 990, 1_080, 1_140, 1_090, 1_210, 1_260]),
                  ("no cause in the record", [3_900, 3_700, 4_100, 3_800, 3_600, 4_000, 3_500, 3_300, 3_700, 3_400, 3_200, 3_410])],
        "col_label": "Audit month", "col_total": "All gone",
        "caption": "Six causes. Only the last has no cause in the record; it is the one that is shown as a share of the ids audited."}
_FM = ["2026-05"] + _GM
_fam = lambda base, grow, seed: [round(base * (1 + grow * i) * (1 + (((seed * 31 + i * 17) % 11) - 5) / 180)) for i in range(13)]   # noqa: E731
FAMILIES = {"months": _FM, "low": (4,), "what": "Events per created_at month, by family", "tip": "events",
            "above": "events per `created_at` month, one chart per family; each has its own scale from 0; hatched: low coverage",
            "series": [("Reactions", _fam(17_900_000, .028, 1)), ("Notes", _fam(11_600_000, .025, 2)),
                       ("Profiles and lists", _fam(4_300_000, .015, 3)), ("Gift wraps", _fam(3_700_000, -.004, 4)),
                       ("Reposts", _fam(1_800_000, .019, 5)), ("Zaps", _fam(900_000, .053, 6)), ("others", _fam(5_600_000, .019, 7))],
            "caption": "The six largest families and the others. The value beside each name is the last month."}

API = {
    "cover-curve": ("/v1/stats/relay-cover?month=2027-05", "SELECT pos, relay_url, events, share_cum\nFROM bb.relay_cover\nWHERE month = '2027-05-01'\nORDER BY pos;"),
    "gone-causes": ("/v1/stats/gone?since=2026-06&until=2027-05", "SELECT month, retention, superseded, deleted, expired, not_classifiable, unexplained, audited\n"
                    "FROM bb.gone_month\nWHERE month >= '2026-06-01'\nORDER BY month;"),
    "families-months": ("/v1/stats/events?period=month&group=family&since=2026-05&until=2027-05",
                        "SELECT toStartOfMonth(day) AS month, family, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-05-01'\n"
                        "GROUP BY month, family\nORDER BY month, events DESC;"),
    "arrival-event": (f"/v1/events/{EID}/relays",
                      f"SELECT relay_url, method, first_seen, delay_ms\nFROM bb.sightings_of(id = '{EID}')\nORDER BY first_seen;"),
    "coverage-relays": (f"/v1/events/{EID}/relays",
                        f"SELECT relay_url, method, t_from, t_to, status\nFROM bb.session\nWHERE relay_url IN (SELECT relay_url FROM bb.sightings_of(id = '{EID}'))\n"
                        "  AND started >= now() - INTERVAL 7 DAY\nORDER BY relay_url, started;"),
    "meter-coverage": (f"/v1/events/{METER_EID}/relays", None),
    "health-relay": (f"/v1/relays/wss/relay.damus.io",
                     f"SELECT day, rounds, answered, open_ok, read_ok, open_p50_ms, health\n"
                     f"FROM bb.relay_health_day\nWHERE relay_url = '{DAMUS}' AND day >= today() - 29\nORDER BY day;"),
    "rounds": (f"/v1/relays/wss/relay.damus.io",
               f"SELECT type, at, status, reason, ms\nFROM bigbrotr.checks\nWHERE relay = (SELECT relay_id FROM bb.relay WHERE url = '{DAMUS}')\n  AND toDate(at) = '{{day}}'\nORDER BY at;"),
    "rate-24h": (None,
                 "SELECT toStartOfFiveMinutes(first_seen) AS t, count() / 300 AS per_second\nFROM bb.sighting\n"
                 "WHERE first_seen >= now() - INTERVAL 24 HOUR\nGROUP BY t\nORDER BY t;"),
    "rate-24h-method": (None,
                        "SELECT toStartOfFiveMinutes(first_seen) AS t, method, count() / 300 AS per_second\nFROM bb.sighting\n"
                        "WHERE first_seen >= now() - INTERVAL 24 HOUR\nGROUP BY t, method\nORDER BY t, method;"),
    "ins-days": (None, "SELECT ins, count() AS events\nFROM bb.event\nWHERE ins >= '2027-05-12'\nGROUP BY ins\nORDER BY ins;"),
    "relays-per-event": (None, "SELECT relays, count() AS events\nFROM (SELECT id, uniq(relay) AS relays FROM bb.sighting GROUP BY id)\nGROUP BY relays\nORDER BY relays;"),
    "rtt-relays": ("/v1/relays?state=active",
                   "SELECT r.network, c.relay_url, c.ms\nFROM bb.relay_check_latest AS c\nINNER JOIN bb.relay AS r ON r.url = c.relay_url\n"
                   "WHERE c.type = 'open' AND c.status = 'ok' AND r.state = 'active';"),
    "overlap-top": ("/v1/relays?sort=sightings_24h",
                    "SELECT a.relay, b.relay, uniqExact(a.id) AS shared\nFROM bb.sighting AS a\nINNER JOIN bb.sighting AS b ON a.id = b.id\n"
                    "WHERE a.ins >= today() - 29\nGROUP BY a.relay, b.relay;"),
    "dense": (f"/v1/events/{DENSE_EID}/relays", None),
    "unrecorded": (f"/v1/events/{UNREC_EID}/relays", None),
    "relay-sessions": ("/v1/relays/wss/relay.damus.io", None),
    "spark-relays": ("/v1/relays?sort=sightings_24h", "SELECT relay, toDate(first_seen) AS day, count() AS sightings\nFROM bb.sighting\n"
                     "WHERE first_seen >= today() - 14 AND first_seen < today()\nGROUP BY relay, day\nORDER BY relay, day;"),
}
_SA = ["bb.sighting", "bb.session"]
STATE_CHARTS = {
    "state-arrival-one": {"form": "arrival", "src": _SA, "data": ARRIVAL_ONE, "asof": datetime(2027, 6, 3, 9, 11, 40, tzinfo=UTC), "api": "arrival-event"},
    "state-arrival-normal": {"form": "arrival", "src": _SA, "data": dict(ARRIVAL_EVENT, caption="Normal: 7 relays with a sighting, one absent row "
                             "with its proof, one unknown row with its reason. The offsets are text at the right."), "api": "arrival-event"},
    "state-arrival-dense": {"form": "arrival", "src": _SA, "data": ARRIVAL_DENSE, "api": "dense"},
    "state-arrival-selected": {"form": "arrival", "src": _SA, "data": ARRIVAL_SELECTED, "api": "arrival-event"},
    "state-arrival-focus": {"form": "arrival", "src": _SA, "data": ARRIVAL_FOCUS, "api": "arrival-event"},
    "state-arrival-unrecorded": {"form": "arrival", "src": _SA, "data": ARRIVAL_UNRECORDED, "api": "unrecorded"},
    "state-arrival-index": {"form": "arrival", "src": _SA, "data": ARRIVAL_INDEX, "api": "arrival-event"},
    "state-arrival-error": {"form": "arrival", "src": _SA, "data": ARRIVAL_ERROR, "api": "arrival-event"},
    "state-arrival-empty": {"form": "arrival", "src": _SA, "data": ARRIVAL_EMPTY, "api": "arrival-event"},
    "state-cov-normal": {"form": "coverage", "src": ["bb.session"], "data": COV_NORMAL, "api": "coverage-relays"},
    "state-cov-nosession": {"form": "coverage", "src": ["bb.session"], "data": COV_NOSESSION, "api": "coverage-relays"},
    "state-cov-refused": {"form": "coverage", "src": ["bb.session"], "data": COV_REFUSED, "api": "relay-sessions"},
    "state-cov-restart": {"form": "coverage", "src": ["bb.session"], "data": COV_RESTART, "api": "coverage-relays"},
}
CHARTS = {
    "cover-curve": {"form": "cumulative", "src": ["bb.relay_cover"], "data": COVER},
    "gone-causes": {"form": "stacked", "src": ["bb.gone_month"], "data": GONE},
    "families-months": {"form": "multiples", "src": ["bb.kind_day"], "data": FAMILIES},
    "arrival-event": {"form": "arrival", "src": ["bb.sighting", "bb.session"], "data": ARRIVAL_EVENT},
    "health-relay": {"form": "health", "src": ["bb.relay_health_day"], "data": HEALTH_RELAY},
    "rate-24h": {"form": "series", "src": ["bb.sighting"],
                 "data": {"series": [("all", RATE)], "gaps": [GAP], "unit": "per s", "what": "sightings per second, 5 min average", "y": "per second, 5 min average",
                          "t0": RATE[0][0], "t1": NOW, "ticks_h": 3}},
    "rate-24h-method": {"form": "series", "src": ["bb.sighting"],
                        "data": {"series": [(m, RATE_METHOD[m]) for m in ("live", "req", "neg")], "gaps": [GAP], "unit": "per s",
                                 "what": "sightings per second by method, 5 min average", "y": "per second, 5 min average",
                                 "y_narrow": "per second, 5 min average; the unit of every end label", "t0": RATE[0][0], "t1": NOW, "ticks_h": 3}},
    "ins-days": {"form": "columns", "src": ["bb.event"], "data": INS},
    "coverage-relays": {"form": "coverage", "src": ["bb.session"], "data": COVERAGE},
    "relays-per-event": {"form": "hist", "src": ["bb.sighting"], "data": RELAYS_PER_EVENT},
    "rtt-relays": {"form": "rtt", "src": ["bb.relay_check_latest", "bb.relay"], "data": RTT},
    "overlap-top": {"form": "overlap", "src": ["bb.sighting"], "data": OVERLAP},
    "rounds-0527": {"form": "rounds", "src": ["bigbrotr.checks"], "data": ROUNDS_0527},
    "rounds-0520": {"form": "rounds", "src": ["bigbrotr.checks"], "data": ROUNDS_0520},
    "spark-relays": {"form": "sparks", "src": ["bb.sighting", "bb.relay"], "data": SPARKS},
    "meter-coverage": {"form": "meter", "src": ["bb.sighting", "bb.session"], "data": COVER_METER},
    "state-empty": {"form": "state", "src": ["bb.sighting"], "data": {"kind": "empty"}},
    "state-unrecorded": {"form": "state", "src": ["bb.sighting", "bb.session"], "data": {"kind": "unrecorded"}},
    "state-error": {"form": "state", "src": ["bb.sighting"], "data": {"kind": "error"}},
    "wrong-gap": {"form": "mini-gap", "src": ["bb.sighting"], "data": {"pts": _small_series(True), "wrong": True}},
    "right-gap": {"form": "mini-gap", "src": ["bb.sighting"], "data": {"pts": _small_series(True), "wrong": False}},
    "wrong-linear": {"form": "mini-arrival", "src": ["bb.sighting"], "data": {"ev": ARRIVAL_EVENT, "wrong": True}},
    "right-log": {"form": "mini-arrival", "src": ["bb.sighting"], "data": {"ev": ARRIVAL_EVENT, "wrong": False}},
    "wrong-colour": {"form": "mini-cells", "src": ["bb.relay_health_day"], "data": {"health": HEALTH_RELAY, "wrong": True}},
    "right-lens": {"form": "mini-cells", "src": ["bb.relay_health_day"], "data": {"health": HEALTH_RELAY, "wrong": False}},
    "palette-swatches": {"form": "palette-swatches"},
    **{k: {"form": "spark", "src": ["bb.sighting"], "data": v} for k, v in SPARK_CELLS.items()},
    "palette-measured": {"form": "palette-measured"},
    "palette-sim": {"form": "palette-sim"},
    "palette-ramp": {"form": "palette-ramp"},
    **STATE_CHARTS,
}


# ---------------------------------------------------------------- the charts of the product pages
# A module of tools/routes/ that draws a chart holds its entries in CHARTS and API dicts of its own (the same
# forms as above); they join the registry here, so tools/charts.py checks them like every other chart.
def _product_charts():
    import importlib
    import routes
    for name in routes.MODULES:
        try:
            mod = importlib.import_module(f"routes.{name}")
        except ModuleNotFoundError as e:
            if e.name == f"routes.{name}":
                continue
            raise
        for k, v in getattr(mod, "CHARTS", {}).items():
            if k in CHARTS:
                raise SystemExit(f"chart_data: routes.{name} repeats the chart {k!r}")
            CHARTS[k] = v
        API.update(getattr(mod, "API", {}))


_product_charts()
