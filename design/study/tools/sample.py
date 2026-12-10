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
LISTEN = "127.0.0.1:7070"
AS_OF = datetime(2026, 12, 9, 10, 42, 17, tzinfo=UTC)        # as_of_ms 1796812937104
AS_OF_MS = 1796812937104
COMPLETE_TO = "2026-12-08"                                   # the last insert day the statistics job finished
MONTH = "2026-11"                                            # the last complete month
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
COVERAGE_MONTH = {"month": MONTH, "relays_collected": 1604, "relays_covered": 1301, "partial": 151, "refused": 96,
                  "paused": 11, "not_asked": 45, "weighted_ratio": 0.91, "low_coverage": False, "events": 58212004}
assert sum(COVERAGE_MONTH[k] for k in ("relays_covered", "partial", "refused", "paused", "not_asked")) == 1604
RELAYS_COVERED = 1301        # relays_covered of the month for the kind-less form of seen_only_here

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
    "/relays?scope=known": "relays-known.html",
    "/relays/wss/relay.damus.io": "relay.html",
    "/relays/wss/relay.damus.io?view=checks": "relay-checks.html",
    "/relays/wss/relay.damus.io?view=sessions": "relay-sessions.html",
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
# weighted ratio is under 0.8. 2026-11 is COVERAGE_MONTH; 2026-12 is the month so far, to COMPLETE_TO.
COVERAGE_MONTHS = [
    ("2025-12", 1968, 1290, 0.78), ("2026-01", 1931, 1561, 0.86), ("2026-02", 1897, 1534, 0.88),
    ("2026-03", 1862, 1371, 0.69), ("2026-04", 1820, 1478, 0.89), ("2026-05", 1781, 1449, 0.90),
    ("2026-06", 1745, 1420, 0.90), ("2026-07", 1712, 1395, 0.91), ("2026-08", 1683, 1372, 0.90),
    ("2026-09", 1655, 1350, 0.91), ("2026-10", 1630, 1329, 0.92), ("2026-11", 1604, 1301, 0.91),
    ("2026-12", 1531, 1240, 0.90),
]
assert COVERAGE_MONTHS[-2][1:] == (COVERAGE_MONTH["relays_collected"], COVERAGE_MONTH["relays_covered"],
                                   COVERAGE_MONTH["weighted_ratio"])


def low_coverage(month):
    _, collected, covered, weighted = next(c for c in COVERAGE_MONTHS if c[0] == month)
    return covered / collected < 0.8 or weighted < 0.8


# events per created_at month (kind_day); 2026-11 is the count of the coverage resource
EVENTS_MONTH = {"2025-12": 31_402_118, "2026-01": 44_120_337, "2026-02": 41_904_226, "2026-03": 38_211_904,
                "2026-04": 47_502_118, "2026-05": 49_811_402, "2026-06": 50_330_117, "2026-07": 52_604_881,
                "2026-08": 53_902_440, "2026-09": 54_411_093, "2026-10": 57_004_226, "2026-11": COVERAGE_MONTH["events"]}
ACTIVE_MONTH = 431_877              # active authors of MONTH (the home shows it)
ACTIVE_DAY = 61_204                 # active authors of DAY
GIFT_WRAP_KEYS = 2_940_117          # keys whose every stored event is a kind 1059 gift wrap
CITE_CUT = "cut ins ≤ 2026-12-08 · map 14 · imports none · config 3c1f9a02e7d4 · schema 9"
# ---------------------------------------------------------------- relays, relay, coverage, map
# The rows of the relay list (scope collected, sorted by seen 30 d). The relay page, the coverage page and the
# list read the same row of a relay, so they cannot tell two stories. history: (from month, covered_ratio,
# last_status); removals: (unexplained, audited) of MONTH, or None when the audit compared no id there.
RELAY_ROWS = [
    dict(url="wss://relay.damus.io", network="clearnet", health="up", rtt=88, cdn=None, software="strfry 1.0.4",
         declared=[11, 42, 45, 50, 77], tested=[11, 42, 77], events_30d=31_402_118, soh=(125_608, 0.004),
         removals=(112, 9_104_220), history=("2021-01", 0.98, "ok"), check="2 min", reason=None),
    dict(url="wss://nos.lol", network="clearnet", health="up", rtt=104, cdn=None, software="strfry 1.0.4",
         declared=[11, 40, 77], tested=[11, 77], events_30d=26_951_407, soh=(301_220, 0.011),
         removals=(64, 7_802_331), history=("2022-12", 1.0, "ok"), check="1 min", reason=None),
    dict(url="wss://relay.primal.net", network="clearnet", health="up", rtt=71, cdn=None, software="strfry 1.0.2",
         declared=[11, 40, 50, 77], tested=[11, 77], events_30d=24_810_022, soh=(149_804, 0.006),
         removals=(0, 6_402_118), history=("2023-01", 0.99, "ok"), check="4 min", reason=None),
    dict(url="wss://relay.nostr.band", network="clearnet", health="flaky", rtt=612, cdn=None, software="strfry 0.9.6",
         declared=[11, 45, 50, 77], tested=[11, 77], events_30d=18_604_221, soh=(37_208, 0.002),
         removals=(1_320, 4_402_117), history=("2023-05", 0.41, "interrupted"), check="3 min", reason="timeout 10:35Z"),
    dict(url="wss://nostr.wine", network="clearnet", health="up", rtt=142, cdn=None, software="nostr-rs-relay 0.9.0",
         declared=[11, 42], tested=[11, 42], events_30d=6_143_580, soh=(110_584, 0.018),
         removals=(9, 1_204_009), history=("2023-03", 0.97, "ok"), check="6 min", reason=None),
    dict(url="wss://relay.snort.social", network="clearnet", health="up", rtt=96, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11, 77], events_30d=4_218_440, soh=(12_655, 0.003),
         removals=(0, 990_210), history=("2022-01", 1.0, "ok"), check="2 min", reason=None),
    dict(url="wss://offchain.pub", network="clearnet", health="up", rtt=31, cdn="Cloudflare", software="khatru 0.12",
         declared=[11, 42, 77], tested=[11], events_30d=2_904_118, soh=(26_137, 0.009),
         removals=None, history=("2024-02", 0.88, "ok"), check="5 min", reason=None),
    dict(url="wss://nostr.mom", network="clearnet", health="up", rtt=120, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11, 77], events_30d=1_120_334, soh=(23_527, 0.021),
         removals=(2, 380_004), history=("2023-08", 0.93, "refused"), check="1 min", reason=None,
         paused_until="11:12Z"),
    dict(url="wss://relay.nostr.bg", network="clearnet", health="up", rtt=None, cdn=None, software="strfry 0.9.6",
         declared=[11, 77], tested=[11, 77], events_30d=210_440, soh=(6_102, 0.029),
         removals=(0, 160_220), history=("2024-01", 0.41, "refused"), check="14 min", reason="rate-limited",
         refuses_since="2026-11-24"),
    dict(url=ONION, network="tor", health="up", rtt=1904, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11, 77], events_30d=410_204, soh=(29_534, 0.072),
         removals=(1, 380_112), history=("2024-06", 1.0, "ok"), check="4 min", reason=None),
    dict(url="wss://nostr.oxtr.dev", network="clearnet", health="down", rtt=None, cdn=None, software="strfry 1.0.4",
         declared=[11, 77], tested=[11], events_30d=380_118, soh=(34_590, 0.091),
         removals=None, history=("2024-04", 0.62, "interrupted"), check="5 min", reason="dns, 4th round in a row"),
]
ROW = {r["url"]: r for r in RELAY_ROWS}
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
    data = hashlib.sha256(label.encode()).digest()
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
