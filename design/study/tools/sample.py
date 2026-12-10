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
ONION = "ws://b4voatfeqlwlyipnmfwwqk2fh6dryjpsvoxbl2hcsdjztoct52c63.onion"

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
