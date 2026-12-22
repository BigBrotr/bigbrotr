"""One installation at one moment: the shared facts of every product page.

The numbers come from the examples of the specification (docs/spec/web.md, api.md), so a page and the
specification tell the same story. Every number is a mockup. A page module keeps the facts that only it shows;
a fact that two pages show lives here, so that the two cannot drift.
"""
from datetime import datetime, timezone

UTC = timezone.utc

VERSION = "0.6.0"
COMMIT = "3f9c2ab"
CONFIG = "3c1f9a02"
CONFIG_PUBLIC = "8d07e5b1"
# a page of another installation shape has the hash of its own file (web.md#data-source)
CONFIG_BEHIND = {"config-restart.html": ("census", "3c1f9a02")}     # role, hash it runs
CONFIG_OF = {f: "5e7b2c40" for f in ("home-first-start.html", "status-first-start.html", "stats-first-start.html")}
CONFIG_OF.update({f: "61d4a9e3" for f in ("home-monitor-only.html", "relay-monitor-only.html", "coverage-monitor-only.html",
                                          "stats-monitor-only.html", "relays-monitor-only.html")})
CONFIG_OF.update({"event-imported.html": "0a93f5c8", "config-restart.html": "9b62e0f4", "relays-census-off.html": "c40e6f18",
                  "map-no-geo.html": "2b9a5d73", "stats-replication-list.html": "7d20c9b1",
                  "relay-not-collected.html": "7d20c9b1"})                                     # the same file with serve.access = "public"
LISTEN = "127.0.0.1:7070"
IDENTITY_NAME = "Example Observatory"                        # [identity] name of /v1/meta: the context line of a public page
ORIGIN = "https://observatory.example.org"                    # the public address: og:url and og:image are absolute
CONTACT = "ops@example.org"                                  # [identity] contact, as a mail address
AS_OF = datetime(2026, 12, 9, 10, 42, 17, tzinfo=UTC)        # as_of_ms 1796812937104
AS_OF_MS = 1796812937104
COMPLETE_TO = "2026-12-08"                                   # the last insert day the statistics job finished
MONTH = "2026-11"                                            # the last complete month
MONTH_OPEN = "2026-12"                                       # the month not closed yet
DAY = "2026-12-08"                                           # the last complete day
STARTED = "2026-01-02"                                       # the first insert day

# ---------------------------------------------------------------- the relays
COLLECTED = 1482
KNOWN = 21604
ADDRESSES = 1103
ADDRESSES_CDN = 58
KNOWN_ADDRESSES = 11870
KNOWN_ADDRESSES_CDN = 476
HEALTH = {"up": 1301, "flaky": 61, "down": 120}              # of the collected relays; unknown below
HEALTH_UNKNOWN = 0
PAUSED = 9
REFUSING = 3
CANDIDATES = 1184
ALIASES = 27

# the month of the coverage resource (by=month); the five parts add up to relays_collected of the month
# (api.md#res-coverage, cli.md: 1,294 of 1,482 for the kind-less form; kind 1 has its own pair, KIND1_COVERED)
COVERAGE_MONTH = {"month": MONTH, "relays_collected": 1482, "relays_covered": 1294, "partial": 92, "refused": 40,
                  "paused": 12, "not_asked": 44, "weighted_ratio": 0.91, "low_coverage": False, "events": 58212004}
assert sum(COVERAGE_MONTH[k] for k in ("relays_covered", "partial", "refused", "paused", "not_asked")) == 1482
RELAYS_COVERED = 1294        # relays_covered of the month for the kind-less form of seen_only_here
KIND1_COVERED = (1301, 0.93)  # relays_covered(2026-11, kind 1) and its weighted ratio (api.md#res-stats, web.md#stats)

# ---------------------------------------------------------------- the example event
EID = "9d2dc522bf353675b9d3a40c5c392286e04454296933fd2ed9914b55ca8bf06b"
NOTE = "note1n5ku2g4lx5m8twwn5sx9cwfzsmsyg4pfdyel6tkej994tj5t7p4sp9yzg7"
SIG = ("1a26f3c041b7a011147fba838553109abe0a91ed7c90ba3374454e60f3d34d70"
       "9403798fd869f4d46ed28e05c176e5c9c1de94e302e8d83086d0e638faeb2107")
CREATED_AT = 1795874591                                      # 2026-11-28 14:03:11 UTC
PRESENCE = {"relays": 1482, "served": 24, "announced": 2, "absent": 1204, "stopped": 1, "unknown": 252,
            "stopped_by_cause": {"retention": 0, "superseded": 0, "deleted": 0, "expired": 0, "not_classifiable": 0,
                                 "unexplained": 1},
            "unknown_by_reason": {"not_asked": 230, "refused": 14, "not_provable": 8, "restricted_kind": 0, "removed": 0}}
assert PRESENCE["served"] + PRESENCE["announced"] + PRESENCE["absent"] + PRESENCE["unknown"] == PRESENCE["relays"]
assert sum(PRESENCE["unknown_by_reason"].values()) == PRESENCE["unknown"]

# ---------------------------------------------------------------- the example author
PUBKEY = "74b5e5ee60b911b3e732c05bad4e1188179bd4ee88d801d71c043fb8d46e9742"
NPUB = "npub1wj67tmnqhygm8eejcpd66ns33qteh48w3rvqr4cuqslm34rwjapq7gemf6"
NAME = "mara"
NIP05 = "mara@example.org"

# ---------------------------------------------------------------- the example relay
RELAY = "wss://relay.damus.io"
ONION = "ws://b4voatfeqlwlyipnmfwwqk2fh6dryjpsvoxbl2hcsdjztoct52c63qyd.onion"

# the files of the specimen that draw a route: a link to a drawn route opens its page here (web.href)
DRAWN = {
    "/": "index.html",
    "/status": "status.html",
    "/relays": "relays.html",
    "/relays?view=directory": "relays.html",
    "/relays?view=collection": "relays-collection.html",
    "/relays?scope=known": "relays-known.html",
    "/relays/wss/relay.damus.io": "relay.html",
    "/relays/wss/relay.damus.io?view=checks": "relay-checks.html",
    "/relays/wss/relay.damus.io?view=sessions": "relay-sessions.html",
    "/relays/wss/relay.damus.io?view=collection": "relay-collection.html",
    "/relays/wss/relay.damus.io?view=docs": "relay-docs.html",
    f"/events/{EID}": "event.html",
    f"/events/{EID}?presence=absent": "event-absent.html",
    f"/events/{EID}?presence=unknown": "event-unknown.html",
    "/events": "events.html",
    f"/authors/{NPUB}": "author.html",
    "/coverage": "coverage.html",
    "/stats": "stats.html",
    "/stats/events": "stats-events.html",
    "/stats/replication": "stats-replication.html",
    "/stats/active-authors": "stats-active-authors.html",
    "/stats/deletions": "stats-deletions.html",
    "/stats/overlap": "stats-overlap.html",
    "/stats/delay": "stats-delay.html",
    "/map": "map.html",
    "/config": "config.html",
    "/about": "about.html",
    "/login": "login.html",
}

# ---------------------------------------------------------------- statistics
# The kind-less coverage of each created_at month (the denominators of events, active authors and new authors):
# (month, relays_collected, relays_covered, weighted_ratio). relays_collected(M) counts every relay read from the
# start of M to the cut, so an older month has more; a month is low coverage when covered / collected or the
# weighted ratio is under 0.8. 2026-11 is COVERAGE_MONTH; 2026-12 is the month so far, to COMPLETE_TO. Every relay
# collected today was read in 2026-12 and none stopped since 2026-11-01, so both months count the 1,482 of today.
COVERAGE_MONTHS = [
    ("2025-12", 1846, 1290, 0.78), ("2026-01", 1809, 1561, 0.86), ("2026-02", 1775, 1534, 0.88),
    ("2026-03", 1740, 1371, 0.69), ("2026-04", 1698, 1478, 0.89), ("2026-05", 1659, 1449, 0.90),
    ("2026-06", 1623, 1420, 0.90), ("2026-07", 1590, 1395, 0.91), ("2026-08", 1561, 1372, 0.90),
    ("2026-09", 1533, 1350, 0.91), ("2026-10", 1508, 1316, 0.92), ("2026-11", 1482, 1294, 0.91),
    ("2026-12", 1482, 1240, 0.90),
]
assert COVERAGE_MONTHS[-2][1:] == (COVERAGE_MONTH["relays_collected"], COVERAGE_MONTH["relays_covered"],
                                   COVERAGE_MONTH["weighted_ratio"])


def low_coverage(month):
    _, collected, covered, weighted = next(c for c in COVERAGE_MONTHS if c[0] == month)
    return covered / collected < 0.8 or weighted < 0.8


# events per created_at month (kind_day); 2026-11 is the count of the coverage resource
EVENTS_MONTH = {"2025-12": 31_402_118, "2026-01": 44_120_337, "2026-02": 41_904_226, "2026-03": 38_211_904,
                "2026-04": 47_502_118, "2026-05": 49_811_402, "2026-06": 50_330_117, "2026-07": 52_604_881,
                "2026-08": 53_902_440, "2026-09": 54_411_093, "2026-10": 55_973_081, "2026-11": COVERAGE_MONTH["events"]}
ACTIVE_MONTH = 431_877              # active authors of MONTH (the home shows it)
ACTIVE_DAY = 61_204                 # active authors of DAY
EVENTS_DAY = 1_993_155              # events of DAY (kind_day)
GIFT_WRAP_KEYS = 2_940_117          # keys whose every stored event is a kind 1059 gift wrap
CITE_CUT = "cut ins ≤ 2026-12-08 · map 14 · imports 1 · config 3c1f9a02e7d4 · schema 9"
# ---------------------------------------------------------------- relays, relay, coverage, map
# The rows of the relay list (scope collected, sorted by seen 30 d). The relay page, the coverage page and the
# list read the same row of a relay, so they cannot tell two stories. history: (from month, covered_ratio,
# last_status); removals: (unexplained, audited) of MONTH, or None when the audit compared no id there; soh: (events,
# share, (declared yes, no, unknown)) of MONTH.
RELAY_ROWS = [
    dict(url="wss://relay.damus.io", network="clearnet", health="up", rtt=88, cdn=None, software="strfry 1.0.4",
         declared=[11, 42, 45, 50, 77], tested=[11, 42, 77], events_30d=31_402_118, soh=(125_608, 0.004, (80_712, 41_186, 3_710)),
         removals=(112, 9_104_220), history=("2021-01", 0.98, "ok"), check="4 min", reason=None),
    dict(url="wss://nos.lol", network="clearnet", health="up", rtt=104, cdn=None, software="strfry 1.0.4",
         declared=[11, 40, 77], tested=[11, 77], events_30d=26_951_407, soh=(301_220, 0.011, (183_744, 105_427, 12_049)),
         removals=(64, 7_802_331), history=("2022-12", 1.0, "ok"), check="1 min", reason=None),
    dict(url="wss://relay.primal.net", network="clearnet", health="up", rtt=71, cdn=None, software="strfry 1.0.2",
         declared=[11, 40, 50, 77], tested=[11, 77], events_30d=24_810_022, soh=(149_804, 0.006, (91_380, 52_432, 5_992)),
         removals=(0, 6_402_118), history=("2023-01", 0.99, "ok"), check="4 min", reason=None),
    dict(url="wss://relay.nostr.band", network="clearnet", health="flaky", rtt=612, cdn=None, software="strfry 0.9.6",
         declared=[11, 45, 50, 77], tested=[11, 77], events_30d=18_604_221, soh=(37_208, 0.002, (22_697, 13_023, 1_488)),
         removals=(1_320, 4_402_117), history=("2023-05", 0.41, "interrupted"), check="3 min", reason="timeout 10:35Z"),
    dict(url="wss://nostr.wine", network="clearnet", health="up", rtt=142, cdn=None, software="nostr-rs-relay 0.9.0",
         declared=[11, 42], tested=[11, 42], events_30d=6_143_580, soh=(110_584, 0.018, (67_456, 38_705, 4_423)),
         removals=(9, 1_204_009), history=("2023-03", 0.97, "ok"), check="6 min", reason=None),
    dict(url="wss://relay.snort.social", network="clearnet", health="up", rtt=96, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11, 77], events_30d=4_218_440, soh=(12_655, 0.003, (7_720, 4_429, 506)),
         removals=(0, 990_210), history=("2022-01", 1.0, "ok"), check="2 min", reason=None),
    dict(url="wss://offchain.pub", network="clearnet", health="up", rtt=31, cdn="Cloudflare", software="khatru 0.12",
         declared=[11, 42, 77], tested=[11], events_30d=2_904_118, soh=(26_137, 0.009, (15_944, 9_148, 1_045)),
         removals=None, history=("2024-02", 0.88, "ok"), check="5 min", reason=None),
    dict(url="wss://nostr.mom", network="clearnet", health="up", rtt=120, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11, 77], events_30d=1_120_334, soh=(23_527, 0.021, (14_351, 8_235, 941)),
         removals=(2, 380_004), history=("2023-08", 0.93, "refused"), check="1 min", reason=None,
         paused_until="11:12Z", refusal="HTTP 429"),
    dict(url="wss://relay.nostr.bg", network="clearnet", health="up", rtt=None, cdn=None, software="strfry 0.9.6",
         declared=[11, 77], tested=[11], events_30d=210_440, soh=(7_980, 0.029, (4_868, 2_793, 319)),
         removals=(0, 160_220), history=("2024-01", 0.41, "refused"), check="5 h 30 min", reason="http 429",
         refuses_since="2026-12-02", next_try="11:12Z", refusal="HTTP 429"),
    dict(url=ONION, network="tor", health="up", rtt=1904, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11, 77], events_30d=410_204, soh=(29_534, 0.072, (18_016, 10_337, 1_181)),
         removals=(1, 380_112), history=("2024-06", 1.0, "ok"), check="4 min", reason=None),
    dict(url="wss://nostr.oxtr.dev", network="clearnet", health="down", rtt=None, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11], events_30d=380_118, soh=(34_590, 0.091, (21_100, 12_106, 1_384)),
         removals=None, history=("2024-04", 0.62, "interrupted"), check="5 min", reason="dns, since 2026-12-06"),
]
ROW = {r["url"]: r for r in RELAY_ROWS}
assert all(sum(r["soh"][2]) == r["soh"][0] for r in RELAY_ROWS)
# What a relay offers, for the directory view of the list, the fact sheet of the relay page and the compare page.
# access: the NIP-11 limitation and what the checks saw (open, auth, payment). writes: the write probe as words, or
# None when the probe did not run for the relay ("not tested"). keeps: (days, "measured" or "declared"), "no limit"
# (the oldest event asked for was returned) or None (no audit: "not audited"). declared_by: the authors whose stored
# kind 10002 lists the relay as a write relay. flag: a line under the name, only when true.
DIRECTORY = {
    "wss://relay.damus.io": dict(access="open", writes="accepted, kept", keeps=(90, "measured"), declared_by=41_200),
    "wss://nos.lol": dict(access="open", writes="accepted, kept", keeps="no limit", declared_by=38_410),
    "wss://relay.primal.net": dict(access="open", writes="accepted, kept", keeps="no limit", declared_by=52_880),
    "wss://relay.nostr.band": dict(access="open", writes="accepted", keeps=(365, "declared"), declared_by=6_120,
                                   flag="serves direct-message kinds without AUTH"),
    "wss://nostr.wine": dict(access="auth, payment", writes=None, keeps="no limit", declared_by=9_120),
    "wss://relay.snort.social": dict(access="open", writes="accepted, kept", keeps="no limit", declared_by=18_204),
    "wss://offchain.pub": dict(access="auth", writes="refused", keeps=None, declared_by=2_940),
    "wss://nostr.mom": dict(access="open", writes="accepted, kept", keeps=(30, "measured"), declared_by=1_870),
    "wss://relay.nostr.bg": dict(access="open", writes=None, keeps="no limit", declared_by=410),
    ONION: dict(access="open", writes="accepted, kept", keeps=(365, "declared"), declared_by=212),
    "wss://nostr.oxtr.dev": dict(access="open", writes="refused", keeps=None, declared_by=1_004),
}
assert set(DIRECTORY) == set(ROW)
for _u, _dir in DIRECTORY.items():
    assert (_dir["keeps"] is None) == (ROW[_u]["removals"] is None), _u       # a measured horizon needs an audit
# the relay counts by country and network (GET /v1/relays/counts, scope collected): relays, addresses
NETWORKS = [("clearnet", 1388, 1009, 58), ("tor", 89, 89, 0), ("i2p", 4, 4, 0), ("loki", 1, 1, 0)]
assert sum(r for _, r, _, _ in NETWORKS) == COLLECTED and sum(a for _, _, a, _ in NETWORKS) == ADDRESSES
COUNTRIES = [("US", "United States", 402, 340), ("DE", "Germany", 291, 228), ("FI", "Finland", 94, 61),
             ("FR", "France", 86, 63), ("NL", "Netherlands", 70, 52), ("CA", "Canada", 51, 40),
             ("GB", "United Kingdom", 43, 35), ("JP", "Japan", 38, 30), ("SG", "Singapore", 29, 22),
             ("CH", "Switzerland", 21, 17)]
OTHER_COUNTRIES = (31, 112, 95)        # countries, relays, addresses
NO_GEO = (33, 26)                      # clearnet relays whose address has no answer in the geo database
CDN = (118, 58)                        # relays on addresses in the shipped CDN ranges, and those addresses
assert sum(c[2] for c in COUNTRIES) + OTHER_COUNTRIES[1] + NO_GEO[0] + CDN[0] == NETWORKS[0][1]
assert sum(c[3] for c in COUNTRIES) + OTHER_COUNTRIES[2] + NO_GEO[1] == NETWORKS[0][2]


# ---------------------------------------------------------------- search, rank
def npub_of(label):
    """A made-up public key for a label, as a valid bech32 npub (NIP-19): the specimen keeps it at every build."""
    import hashlib
    return npub_hex(hashlib.sha256(label.encode()).hexdigest())


def npub_hex(hx):
    """The bech32 npub (NIP-19) of a public key in hex, and the hex."""
    data = bytes.fromhex(hx)
    cs = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
    acc, bits, five = 0, 0, []
    for b in data:
        acc, bits = (acc << 8) | b, bits + 8
        while bits >= 5:
            bits -= 5
            five.append((acc >> bits) & 31)
    if bits:
        five.append((acc << (5 - bits)) & 31)
    gen = [0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3]
    chk = 1
    for v in [ord(c) >> 5 for c in "npub"] + [0] + [ord(c) & 31 for c in "npub"] + five + [0] * 6:
        top, chk = chk >> 25, (chk & 0x1FFFFFF) << 5 ^ v
        for i in range(5):
            chk ^= gen[i] if (top >> i) & 1 else 0
    chk ^= 1
    return "npub1" + "".join(cs[v] for v in five) + "".join(cs[(chk >> 5 * (5 - i)) & 31] for i in range(6)), data.hex()


DRAWN.update({
    "/search": "search.html",
    "/rank": "rank.html",
    f"/rank?from={NPUB}": "rank-from.html",
})


# analytics: the routes of the analytics pages of v0.8 (tools/routes/analytics.py)
DRAWN.update({
    "/stats/arrival-spread": "stats-arrival-spread.html",
    "/stats/id-checks": "stats-id-checks.html",
    "/stats/deletion-compliance": "stats-deletion-compliance.html",
    "/stats/no-holder-left": "stats-no-holder-left.html",
    "/stats/selective-absence": "stats-selective-absence.html",
})
# reach, zaps, author rank
DRAWN.update({
    "/stats/relay-reach": "stats-relay-reach.html",
    "/stats/zaps": "stats-zaps.html",
})
# relay reach of the last 30 closed days (bb.relay_reach(30)), clearnet: url, reachable, unreachable, unknown, refused
# hours, checks, open p50 ms, read p50 ms, latency values. The four hours add up to the 720 h of the window.
# The census did not run on 2026-11-21 (the health chart of the relay page): no relay has a check that day, so at most
# 29 × 48 checks, and the whole day is unknown for every relay: a time outside every census round slice is judged by
# nothing (statistics.md#relay-reach). relay.damus.io: 3 failed rounds in a row on 11-27 make it down until the next round answered, 0.5 h; 2 unknown
# rounds on 12-06 (the canary). relay.nostr.bg refuses this installation since ROW["refuses_since"]: 7 days refused,
# 12 tries on the first day and 4 a day after it (the 6 h pause).
REACH_DAYS = ("2026-11-09", "2026-12-08")
REACH_GAP_H = 24.0
REACH_MAX_CHECKS = 29 * 48
REACH = [
    ("wss://relay.snort.social", 696.0, 0.0, 24.0, 0.0, 1391, 96, 140, 1389),
    ("wss://nos.lol", 694.5, 1.5, 24.0, 0.0, 1390, 104, 150, 1387),
    ("wss://offchain.pub", 692.0, 2.0, 26.0, 0.0, 1388, 31, 44, 1383),
    ("wss://relay.nostr.bg", 526.0, 2.0, 24.0, 168.0, 1092, 118, 171, 1048),
    ("wss://nostr.mom", 670.0, 6.0, 24.0, 20.0, 1362, 120, 166, 1350),
    ("wss://relay.primal.net", 689.0, 7.0, 24.0, 0.0, 1390, 74, 96, 1386),
    ("wss://nostr.wine", 675.8, 20.2, 24.0, 0.0, 1389, 142, 201, 1360),
    ("wss://relay.damus.io", 695.5, 0.5, 24.0, 0.0, REACH_MAX_CHECKS, 92, 128, 1387),
    ("wss://relay.nostr.band", 539.2, 156.8, 24.0, 0.0, 1380, 598, 1210, 1102),
    ("wss://nostr.oxtr.dev", 400.5, 295.5, 24.0, 0.0, 1385, 133, 188, 801),
    ("wss://relay.example.net", 1.5, 0.0, 718.5, 0.0, 3, 210, 260, 3),        # first round 2026-12-08 22:30Z
]
REACH_TOR = [(ONION, 686.0, 10.0, 24.0, 0.0, 1388, 1904, 2402, 1360)]
for _r in REACH + REACH_TOR:
    assert abs(sum(_r[1:5]) - 720) < 1e-6 and _r[3] >= REACH_GAP_H and _r[5] <= REACH_MAX_CHECKS, _r
    if ROW.get(_r[0], {}).get("refuses_since"):          # the refused hours run from that day to the end of the window
        _days = (datetime.fromisoformat(REACH_DAYS[1]) - datetime.fromisoformat(ROW[_r[0]]["refuses_since"])).days + 1
        assert _r[4] == _days * 24, _r


# the names of the kinds the pages show (NIP-01 and the NIPs of each kind): a Kind cell is the number and its name
KIND_NAME = {0: "profile", 1: "text note", 3: "follow list", 5: "deletion request", 6: "repost", 7: "reaction",
             62: "request to vanish", 1059: "gift wrap", 1984: "report", 9734: "zap request", 9735: "zap receipt",
             10002: "relay list", 30023: "long-form content"}

# [resources] memory of this installation (bigbrotr.toml): the configuration page and the rank bound read it
MEMORY_GB = 11


# ---------------------------------------------------------------- the withheld kinds
# The encrypted and the restricted kinds together (README.md#vocabulary): 14 kinds. In `public` mode an anonymous
# reader gets their counts and the words "listed for the operator only", never a list of such events.
ENCRYPTED_KINDS = (4, 13, 445, 1059, 1234, 7374, 7375, 7376, 10013, 17375, 30024, 31234)
RESTRICTED_KINDS = (4, 78, 1059, 30078)
WITHHELD_KINDS = tuple(sorted(set(ENCRYPTED_KINDS) | set(RESTRICTED_KINDS)))
assert len(WITHHELD_KINDS) == 14
WITHHELD_WORDS = "listed for the operator only"
KIND_NAME.update({4: "encrypted direct message", 16: "generic repost", 78: "application data",
                  30078: "application data"})

# ---------------------------------------------------------------- facts and drawn routes of one group of pages
# Each group adds its shared facts and its DRAWN.update({...}) between its two lines.
# group event: the event page and the event list
# The events that a list or a page links by id open their drawn state: a coordinate and its older version, a kind
# stored lean, an event that a deletion request marks, an event of a withheld kind (the forms of an anonymous reader).
import hashlib as _hashlib
DRAWN.update({
    "/events/c7e14b0a5d93f2e861b4a07c3d9e52f18a6b0c4d7e29f3a15b8c6d0e4f7a9b21": "event-address.html",
    "/events/5a0e9c3b7d14f2a68e1b5c07d9f3a2e4b6c8d0f1a3e5c7b9d2f4a6c8e0b1d3f5": "event-replaced.html",
    "/events/c49f2e07b81d4a63f5e09c2b7d18a4e6f30b9c5d2e7a14f8b6c03d9e5a2f40d5": "event-lean.html",
    "/events/e83b5d1f0a7c92e4b6d8f1a3c5e7b9d0f2a4c6e8b1d3f5a7c9e0b2d4f6a8c1e3": "event-deleted-public.html",
    "/events/" + _hashlib.sha256(b"an encrypted direct message").hexdigest(): "event-withheld.html",
    "/events?kinds=4": "events-withheld.html",
    "/events?authors=" + NPUB + "&kinds=4": "events-withheld-author.html",
})
# end of group event
# group author: the author page
# end of group author
# group stats: the statistics index, the question pages, the headline numbers
# the questions and the themes of the index of /stats at this release: the home prints both (routes/stats.py checks them)
STATS_INDEX = (21, 8)
# the routes of the statistics pages that changed their name, and the new ones
DRAWN.pop("/stats/active-authors", None)
DRAWN.pop("/stats/id-checks", None)
DRAWN.update({"/stats/authors": "stats-authors.html", "/stats/summary": "stats-summary.html",
              "/stats/spot-checks": "stats-spot-checks.html"})
# end of group stats
# group operator: status, configuration, about, login
DRAWN.update({
    "/status?refresh=off": "status-paused.html",
})
# end of group operator
# group new: compare, kinds, the map tab, the error pages
# the stored pairs of the overlap table for the six relays with the most events of MONTH (bb.overlap): the events of
# each relay in the month, and the events seen on both relays of a pair. The overlap statistic and the compare page
# read the same pairs.
OVERLAP_TOP = ["relay.damus.io", "nos.lol", "relay.primal.net", "relay.nostr.band", "nostr.wine", "relay.snort.social"]
OVERLAP_EVENTS = [31_204_118, 27_880_442, 24_510_906, 18_512_330, 6_204_330, 4_190_227]
OVERLAP_SHARED = {(0, 1): 22_104_330, (0, 2): 19_880_204, (0, 3): 15_104_226, (0, 4): 4_902_117, (0, 5): 3_510_118,
                  (1, 2): 18_702_441, (1, 3): 14_220_334, (1, 4): 4_410_982, (1, 5): 3_304_402,
                  (2, 3): 12_804_117, (2, 4): 4_004_118, (2, 5): 3_002_330,
                  (3, 4): 3_904_227, (3, 5): 2_904_118, (4, 5): 1_402_441}
DRAWN.update({
    "/relays/compare": "relays-compare.html",
    "/kinds": "kinds.html",
    "/kinds/30023": "kind.html",
    "/kinds/4": "kind-withheld.html",
    "/kinds/20001": "kind-skip.html",
    "/kinds/39701": "kind-unnamed.html",
})
# end of group new
