"""The relay page (`/relays/{scheme}/{host}[/path]`): is it healthy, what do I have from it, which copies did it stop
serving and why, how much do I know of it (web.md#relay). Sub-views by `?view=`: checks, sessions, docs.

Files: relay.html, relay-checks.html, relay-sessions.html, relay-docs.html; the states relay-refused.html (a relay
that refuses this installation), relay-stale.html (the census is behind: health unknown), relay-not-collected.html
(a known relay, not collected), relay-dormant.html (down for 7 days), relay-monitor-only.html (the census
only: nothing collected), relay-alias.html (an alias address).
"""
import random
from datetime import datetime, timedelta, timezone

import sample as S
import web as W
from routes import coverage as COV
from routes.relays import small_pct
from web import C, SEP, a, d, n, q

UTC = timezone.utc
DAMUS = S.ROW[S.RELAY]
BASE = W.relay_path(S.RELAY)                 # /relays/wss/relay.damus.io
JSON = "/v1/relays/wss/relay.damus.io"
DAYS = [datetime(2026, 11, 10, tzinfo=UTC) + timedelta(days=i) for i in range(30)]      # 11-10 … 12-09
STOPPED = "11-21"                            # the census did not run that day (host maintenance)


def _health(seed, refused_from=None, ok_scale=1.0, open_ms=88, read_ms=131):
    """Rounds per day by outcome, and the daily medians of open and read. 48 rounds a day (every 30 min); the last
    day until 10:42, so 22 rounds."""
    rnd = random.Random(seed)
    rounds, opens, reads = [], [], []
    for i, day in enumerate(DAYS):
        if f"{day:%m-%d}" == STOPPED:
            rounds.append(None)
            opens.append(None)
            reads.append(None)
            continue
        total = 22 if i == len(DAYS) - 1 else 48
        r = {"answered": total, "limited": 0, "refused": 0, "failed": 0, "unknown": 0}
        if refused_from and day >= refused_from:
            # the census tries the host only when its pause ends (60 s doubling to 6 h): the other rounds are skip
            tries = 12 if day == refused_from else (1 if i == len(DAYS) - 1 else 4)   # 6 h pauses: 05:12 only, by 10:42
            r = {"answered": 0, "limited": 0, "refused": tries, "failed": 0, "unknown": 0}
        else:
            if f"{day:%m-%d}" == "11-27":
                r["failed"], r["answered"] = 3, total - 3          # three timeouts in a row: flaky, then up again
            if f"{day:%m-%d}" == "12-09":                       # round 1734 and one earlier: new connections refused while
                r["limited"], r["unknown"], r["answered"] = 2, 1, total - 3   # the socket delivers; round 1746: the canary
            if f"{day:%m-%d}" == "12-06":
                r["unknown"], r["answered"] = 2, total - 2         # the canary failed: the census side
        rounds.append(r)
        if refused_from and day >= refused_from:
            opens.append(None)
            reads.append(None)
        else:
            o = int(open_ms * ok_scale + rnd.gauss(0, 4))
            opens.append(o + (40 if f"{day:%m-%d}" == "11-27" else 0))
            reads.append(int(read_ms * ok_scale + rnd.gauss(0, 6)))
    if opens[-1] is not None:
        opens[-1], reads[-1] = open_ms, read_ms
    return rounds, opens, reads


R, O, RD = _health(3)
CAP = (f"Census rounds of relay.damus.io per day, 2026-11-10 to 2026-12-09 10:42 UTC, from this installation. On 2026-11-21 the "
       "census did not run (host maintenance): no round, unknown. A limited round (new connections fail while a socket of "
       "this installation gets answers), a refused round and an unknown round leave the health as it was.")
NOTE_BELOW = "UTC days, 2026 · 12-09 until 10:42 · 11-21: census stopped: unknown"
CHARTS = {
    "relay-health-damus": {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-damus", "asof": S.AS_OF,
                           "data": {"days": DAYS, "rounds": R, "open": O, "read": RD, "relay": "relay.damus.io",
                                    "stopped": "census stopped: unknown", "below": NOTE_BELOW, "caption": CAP}},
}
# the census-behind state: the last round ended at 08:51:40Z, so 12-09 has 18 rounds, two of them limited
R_STALE = R[:-1] + [{"answered": 16, "limited": 2, "refused": 0, "failed": 0, "unknown": 0}]
CHARTS["relay-health-damus-stale"] = {**CHARTS["relay-health-damus"], "data": {
    **CHARTS["relay-health-damus"]["data"], "rounds": R_STALE,
    "below": NOTE_BELOW.replace("12-09 until 10:42", "12-09 until 08:51"),
    "caption": CAP.replace("2026-12-09 10:42 UTC", "2026-12-09 08:51 UTC, the last round")}}
API = {  # the JSON and SQL of the charts of this module (chart_data reads it)
    "relay-health-damus": (f"{JSON}/-/checks?since=1794268800",
                           "SELECT day, rounds, answered, open_ms_p50, read_ms_p50\nFROM bb.relay_health_day\n"
                           "WHERE relay_url = 'wss://relay.damus.io' AND day >= today() - 30\nORDER BY day;"),
}
API["relay-health-damus-stale"] = API["relay-health-damus"]


SEEN_X = [DAYS[0] - timedelta(days=1)] + DAYS[:-1]       # the 30 closed days 11-09 … 12-08, as on the home


def _days(seed, mean):
    rnd = random.Random(seed)
    return [int(mean + rnd.gauss(0, mean * 0.06) + (mean * 0.08 if dd.weekday() >= 5 else 0)) for dd in SEEN_X]


def _to_total(values, total):
    """Scale the days so that they add up to the total of the relay row (seen 30 d), to the event."""
    s = sum(values)
    out = [round(v * total / s) for v in values]
    out[-1] += total - sum(out)
    return out


# monitor only: no collect socket, so no round can be limited (census.md#health-evidence): those rounds answered
R_CENSUS = [None if r is None else {**r, "answered": r["answered"] + r["limited"], "limited": 0} for r in R]
CHARTS["relay-health-damus-census"] = {**CHARTS["relay-health-damus"], "api": "relay-health-damus-census",
                                       "data": {**CHARTS["relay-health-damus"]["data"], "rounds": R_CENSUS,
                                                "caption": CAP.replace("A limited round (new connections fail while a socket of "
                                                                       "this installation gets answers), a refused round",
                                                                       "A refused round")}}
API["relay-health-damus-census"] = API["relay-health-damus"]


SEEN_DAYS = _to_total(_days(5, DAMUS["events_30d"] / 30), DAMUS["events_30d"])
CHARTS["relay-days-damus"] = {"form": "columns", "src": ["bb.relay_day"], "api": "relay-days-damus", "asof": S.AS_OF,
                              "data": {"days": SEEN_X, "values": SEEN_DAYS, "what": "Events seen on relay.damus.io per created_at day",
                                       "above": "events (M), seen by this installation", "below": "`created_at` day (UTC), 2026",
                                       "tip": "events", "col_day": "Day", "col_value": "Events", "height": 96}}
API["relay-days-damus"] = (JSON,
                            "SELECT day, n AS events\nFROM bb.relay_day\nWHERE relay_url = 'wss://relay.damus.io' AND day >= today() - 30\nORDER BY day;")


# ---------------------------------------------------------------- parts
def tabs(current, base=BASE):
    return W.tabs([("Summary", base, current == "summary", None), ("Checks", f"{base}?view=checks", current == "checks", None),
                   ("Sessions", f"{base}?view=sessions", current == "sessions", None),
                   ("NIP-11 documents", f"{base}?view=docs", current == "docs", None)])


def header(url, facts, json, words=None):
    out = W.title("Relay", ent=W.esc(url), json=json, sub=facts)
    for w in words or []:
        out += W.say(w)
    return out


def damus_facts():
    return [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
            f'health {W.lens("relay_health", "up")} <span class="muted">from this installation</span>',
            d("clearnet"),
            f'collected: <code>live</code> and <code>history</code>, method <code>neg</code>',
            f'known since {W.day("2024-03-11")}, discovered in an event',
            f'aliases {a("/relays/wss/relay.damus.io/nostr", d("/nostr"))} and {d("/inbox")}']


LIMITED = ("<b>limited</b> 2 rounds in 24 h: new connections fail while the sockets of this installation get answers "
           "(HTTP 503 without Retry-After). The health stays as it was.")


def nip11_src(url, json):
    """The source line of a NIP-11 block: the document in bigbrotr.docs, through the day row that names it."""
    return W.src(["bigbrotr.docs", "bb.relay_health_day"], json=json,
                 sql=f"SELECT d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\n"
                     f"WHERE h.relay_url = '{url}'\nORDER BY h.day DESC\nLIMIT 1;")


def nums_src(url, json):
    """The source line of "In numbers": the same views and the same SQL on every relay page."""
    return W.src(["bb.relay_check_latest", "bb.relay_day", "bb.seen_only_here", "bb.relay_removal_month"], json=json,
                 sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{url}';")


def numbers():
    census = W.figs([
        ("Open, median of 24 h", q(88, "ms"), f'read {q(131, "ms")}{SEP}{n(45)} checks, from this installation (v4 and v6)'),
        ("Open success, 7 days", f'{n(331)} <span class="unit">of</span> {n(336)}',
         f'rounds attempted; {n(2)} limited, {n(0)} refused, {n(3)} unknown are left out'),
        ("Live session", d(f"#{LIVE_ID:,}"), f'since {d("04:20Z")}{SEP}sockets: live {d(1)}, history {d(0)}'),
        ("Copies, 24 h", n(COPIES24), f'since the start {W.big(352_118_407)}{SEP}rejected {n(0)}'),
    ], "From the census and collect")
    return W.block("numbers", "In numbers", census + record_figs(), aside=f"as of {W.asof()}",
                   source=nums_src(S.RELAY, JSON))


def record_figs():
    soh_events, share, _ = DAMUS["soh"]
    unexpl, audited = DAMUS["removals"]
    return W.figs([
        ("Seen in 30 days", a("#seen", W.big(DAMUS["events_30d"])), "by this installation"),
        (f"Seen only here, {d(S.MONTH)}", a("#seen", W.pct(share)), f'{n(soh_events)} events{SEP}of {n(S.RELAYS_COVERED)} covering'),
        (f"Unexplained, {d(S.MONTH)}", a("#removals", small_pct(unexpl / audited)), f'{n(unexpl)} copies of {W.big(audited)} ids audited'),
        ("History covered", a("#history", W.pct(COV.history_of(S.RELAY)[1])),
         f'<code>req</code> from {W.day(COV.history_of(S.RELAY)[0])}{SEP}last session {W.lens("session_status", "ok")}'),
    ], "From the record")


def health_block(name="relay-health-damus", vantage="v4 and v6", url=S.RELAY):
    cli = f'<p class="cli">In a terminal: <code>{W.unbroken(W.esc(f"bigbrotr relay show {url} --checks --since 30d"))}</code></p>'
    return W.block("health", "Health, 30 days", cli + W.chart(name), aside=f"from this installation, {vantage}", span=12)


def checks_rows(late=False):
    """The latest check of each type. late: the census stopped after its round of 08:51:40Z; this relay's last slot
    in it was 08:38:12Z, so no row is newer."""
    shared = '<span class="muted">shared by the host</span>'
    by_addr = '<span class="muted">shared by the address</span>'
    rnd, doc = ("08:38:12Z", "08:33:03Z") if late else ("10:38:12Z", "10:33:03Z")     # this relay's offset: :08 and :38
    rows = [
        ["open", W.lens("check_status", "ok"), W.at(f"2026-12-09 {rnd}"),
         f'{q(91, "ms")}{SEP}v4 {d("203.0.113.45")}{SEP}tcp {q(61, "ms")}, tls {q(22, "ms")}, upgrade {q(8, "ms")}; dns apart, {q(18, "ms")}'
         f'{SEP}TCP v4 {d("ok")}, v6 none (no AAAA record)', "relay"],
        ["read", W.lens("check_status", "ok"), W.at(f"2026-12-09 {rnd}"), f'{q(131, "ms")}{SEP}{d(1)} event before EOSE', "relay"],
        ["write", W.lens("check_status", "skip"), '<span class="na">–</span>', "write probe off (<code>[census] write_probe = false</code>)", "relay"],
        ["nip11", W.lens("check_status", "ok"), W.at(f"2026-12-09 {doc}"), f'strfry {d("1.0.4")}{SEP}0 conformance errors (rules v1)', "relay"],
        ["http", W.lens("check_status", "ok"), W.at(f"2026-12-09 {rnd}"), f'{d(101)} on upgrade{SEP}server {d("nginx/1.26.2")}', "relay"],
        ["dns", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'A {d("203.0.113.45")}{SEP}AAAA none', shared],
        ["ssl", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'verify {d("ok")}{SEP}Let\'s Encrypt{SEP}valid until {W.day("2027-01-28")}', shared],
        ["net", W.lens("check_status", "skip"), '<span class="na">–</span>', "<code>no-database</code>: <code>[census] asn_database</code> is empty", by_addr],
        ["geo", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'{d("US")}, the place of the address {d("203.0.113.45")}, seen from here', by_addr],
    ]
    return [[d(r[0]), r[1], r[2], r[3], r[4]] for r in rows]


CHECK_COLS = [C("Check", "key"), C("Status", "state", r=True), C("At", "time", k="at"), C("Detail", "words", k="detail"), C("Level", "words", k="level", cls="lvl")]


def latest_checks(late=False, span=12):
    return W.block("checks", "Latest checks",
                   W.table(CHECK_COLS, checks_rows(late), form="list", size="mid", dense=True)
                   + W.more(a(f"{BASE}?view=checks", "Every check, 30 days")),
                   aside=f"pace: every {q(30, 'min')}", span=span,
                   source=W.src(["bb.relay_check_latest"], json=f"{JSON}/-/checks?limit=50",
                                sql="SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = 'wss://relay.damus.io'\nORDER BY type;"))


# the last NIP-11 fetch of the relay: every page that names it reads this one time
NIP11_AT = "2026-12-09 10:33:03Z"


def nip11_block(fetched=NIP11_AT, tested="11 42 77", span=5):
    lim = W.facts([
        ("declared NIPs", d("11 42 45 50 77")),
        ("tested NIPs", f'{d(tested)} <span class="note">what this installation saw work</span>'),
        ("<code>max_limit</code>", d(500)),
        ("<code>max_message_length</code>", d("131,072")),
        ("<code>auth_required</code>", d("false")),
        ("<code>payment_required</code>", d("false")),
        ("<code>restricted_writes</code>", d("false")),
        ("<code>retention</code>", f'kinds {d(1)} and {d(7)}: {q(90, "d")}; every other kind: {q(365, "d")}',
         "as the relay states it: a policy, not a measurement", True),      # words in the text face, the values mono
    ])
    return W.block("nip11", "NIP-11 document", lim + W.more(a(f"{BASE}?view=docs", "The document as text, and its versions")),
                   aside=f"fetched {W.at(fetched)}", span=span,
                   source=nip11_src(S.RELAY, JSON))


def seen_block():
    return W.block("seen", "Events seen, 30 days", W.chart("relay-days-damus"),
                   aside=f"complete to {W.day(S.COMPLETE_TO)}", span=8)


def soh_block():
    soh_events, share, (yes, no, unk) = DAMUS["soh"]
    return W.block("soh", f"Seen only here, {d(S.MONTH)}",
                   W.figs([("Share of the relay's events", W.pct(share), f"{n(soh_events)} events of the month")], "Seen only here")
                   + W.say(f"Among {n(S.RELAYS_COVERED)} relays that covered {d(S.MONTH)}. The author declares this relay as a "
                           f"write relay for {n(yes)}, does not for {n(no)}; for {n(unk)} no stored relay list tells. "
                           "It counts what this installation saw: a copy on a relay it does not collect counts here."),
                   span=4,
                   source=W.src(["bb.seen_only_here", "bb.coverage_month"], json=f"/v1/stats/relays/wss/relay.damus.io?since={S.MONTH}&until={S.MONTH}",
                                sql="SELECT declared, n\nFROM bb.seen_only_here\n"
                                    "WHERE relay_url = 'wss://relay.damus.io' AND month = 202611;"))


REMOVALS = [  # month: retention, superseded, deleted, expired, not classifiable, unexplained, back, audited
    ("2026-09", 0, 2_204, 291, 38, 0, 87, 9, 8_420_118),
    ("2026-10", 0, 2_390, 322, 40, 0, 96, 14, 8_810_441),
    (S.MONTH, 0, 2_611, 340, 41, 0, 112, 12, 9_104_220),
]


def removals_block():
    rows = []
    for m, ret, sup, dele, exp, ncl, unx, back, aud in REMOVALS:
        rows.append([d(m), n(ret), n(sup), n(dele), n(exp), n(ncl), n(unx), n(back), W.big(aud),
                     f'<span title="{unx:,} of {aud:,} ids audited">{small_pct(unx / aud)}</span>'])
    cols = [C("Month", "key"), C("Retention", "num"), C("Superseded", "num"), C("Deleted", "num"), C("Expired", "num"),
            C("Not classifiable", "num"), C("Unexplained", "num"), C("Back", "num"), C("Ids audited", "num"), C("Unexplained share", "num")]
    return W.block("removals", "Removals",
                   W.say("Copies that the relay stopped serving, by cause. Only <b>unexplained</b> is called loss: retention, "
                         "a newer version, a deletion and expiry are causes that the NIPs allow. The relay declares a retention "
                         f"of {q(90, 'd')} for kinds {d(1)} and {d(7)}, and {q(365, 'd')} for the others; no copy went for retention.")
                   + W.table(cols, rows, form="compare", dense=True)
                   + W.more('Each gone copy, with its session: the view <code>bb.transition</code> (SQL below); no page lists them.'),
                   aside="after an audit", span=12,
                   source=W.src(["bb.relay_removal_month", "bb.transition"], json="/v1/stats/relays/wss/relay.damus.io?since=2026-09&until=2026-11",
                                sql="SELECT id, created_at, state, at, session\nFROM bb.transition\n"
                                    "WHERE relay_url = 'wss://relay.damus.io' AND at >= '2026-11-01' AND at < '2026-12-01'\nORDER BY at;"))


DELAY = [  # month: share of copies by delay behind the first live copy anywhere; copies
    ("2026-09", 0.21, 0.58, 0.17, 0.04, 9_802_331),
    ("2026-10", 0.22, 0.57, 0.17, 0.04, 10_204_118),
    (S.MONTH, 0.22, 0.58, 0.16, 0.04, 10_611_027),
]


def delay_block():
    rows = [[d(m), W.pct(a_), W.pct(b), W.pct(c), W.pct(e), W.big(cp)] for m, a_, b, c, e, cp in DELAY]
    # the log2 millisecond buckets of relay_lag, grouped at 1 ms, 1,024 ms and 65,536 ms
    cols = [C("Month", "key"), C("First, under 1 ms", "num", k="first"),
            C("1 ms to 1.024 s", "num", k="1 ms to 1.024 s"), C("1.024 s to 65.5 s", "num", k="1.024 s to 65.5 s"),
            C("65.5 s or more", "num", k="65.5 s or more"), C("Copies", "num")]
    return W.block("delay", "Arrival delay of copies",
                   W.say("How long after the first live copy anywhere this relay's first live copy arrived, for authors that "
                         "declare the relay as a write relay. Measured from this host: another host sees other delays.")
                   + W.table(cols, rows, form="compare", dense=True),
                   aside="measured from this host", span=12,
                   source=W.src(["bb.relay_lag"], json="/v1/stats/relays/wss/relay.damus.io?since=2026-09&until=2026-11",
                                sql="SELECT month, b, n\nFROM bb.relay_lag\nWHERE relay_url = 'wss://relay.damus.io' AND month >= 202609\nORDER BY month, b;"))


def history_rows(url):
    out = []
    for (u, method), (windows, nxt) in COV.BANDS.items():
        if u != url:
            continue
        uid = "hist-" + u.split("://")[1].replace(".", "-") + "-" + method
        out.append([d(method), COV.band(windows, f"{u} {method}: history on created_at", uid), W.pct(COV.covered_share(windows, nxt)),
                    COV.failed_words(windows), COV.next_words(nxt)])
    return out


HIST_COLS = [C("Method", "key"), C(COV.axis_head(), "val", k="", cls="bandc br"), C("Covered", "num", k="covered", r=True),
             C("Stopped windows", "words", k="stopped windows"), C("Next window", "words", k="next window")]


def history_block(url=S.RELAY, extra="", span=12):
    return W.block("history", "History coverage",
                   extra + COV.key() + W.table(HIST_COLS, history_rows(url), form="list", size="wide", dense=True)
                   + W.cap("A gap was never asked: unknown, not zero. A sighting count of 0 in a gap means “not asked”, "
                           "not “absent”."),
                   aside=f"on <code>created_at</code>, {d('2020')} to now", span=span,
                   source=W.src(["bb.coverage(relay_url, method, access)"], json=f"/v1/coverage?relay={url}",
                                sql=f"SELECT t_from, t_to, sessions\nFROM bb.coverage('{url}', 'req', 'anon')\nORDER BY t_from;"))


MEANING = {
    "open": "running now; its final row replaces it",
    "ok": "the whole window, every spot check passed; live: closed by this installation",
    "interrupted": "the stretch walked and checked; the next visit starts there",
    "saturated": "all but one second that held more events than a page",
    "refused": "the host pause began; the stretch walked until then",
    "budget": "the governor took the credit; the stretch walked until then",
    "refused_auth": "the relay asked for AUTH; nothing covered",
    "refused_size": "NIP-77 refused even at a 1 h window; nothing covered",
    "refused_age": "the relay refuses dates past an age; nothing covered",
    "violation": "invalid or unserved ids over 1 %; nothing covered",
    "inconsistent": "a spot check found a claimed absence false; nothing covered",
}
# the sessions of relay.damus.io that ran in the last 24 h (collect.md#revisit): the live subscription, the hourly NIP-77
# revisit of the last 48 h, one daily audit of a month, two history windows. id, method, access, from, to, started,
# ended, found, missing, status.
SESSIONS24 = [
    (81918022, "live", "anon", None, None, "2026-12-09 04:20:00Z", None, 283_412, 0, "open"),
    (81890114, "live", "anon", None, None, "2026-12-08 04:19:58Z", "2026-12-09 04:20:00Z", 1_061_204, 0, "ok"),
    (81916551, "neg", "anon", "2026-11-01", "2026-12-01", "2026-12-09 02:14:20Z", "2026-12-09 02:31:51Z", 9_102_211, 2, "inconsistent"),   # the month audit: 9.1 M ids
    (81909003, "req", "anon", "2022-03-28", "2022-06-01", "2026-12-08 22:40:12Z", "2026-12-08 22:47:30Z", 41_208, 0, "ok"),
    (81902761, "req", "anon", "2022-03-01", "2022-03-28", "2026-12-08 20:02:41Z", "2026-12-08 20:03:30Z", 8_114, 0, "interrupted"),
] + [   # the hourly revisits: 11:01 of 12-08 to 10:01 of 12-09, each over the 48 h before it
    (81921380 - 140 * i, "neg", "anon", f"2026-12-0{7 if 10 - i >= 0 else 6}", f"2026-12-0{9 if 10 - i >= 0 else 8}",
     f"2026-12-0{9 if 10 - i >= 0 else 8} {(10 - i) % 24:02d}:01:0{i % 7 + 2}Z", f"2026-12-0{9 if 10 - i >= 0 else 8} {(10 - i) % 24:02d}:01:{i % 7 + 8:02d}Z",
     1_640 + (i * 211) % 640, 0, "ok") for i in range(24)]
# a session id follows the time it started: the ids of the day count up from the session that started first
SESSIONS24 = [(81890114 + 1_271 * k,) + s[1:] for k, s in enumerate(sorted(SESSIONS24, key=lambda s: s[5]))]
AUDIT_ID = next(s[0] for s in SESSIONS24 if s[9] == "inconsistent")
LIVE_ID = next(s[0] for s in SESSIONS24 if s[9] == "open")            # the live session the relay page names
COPIES24 = sum(s[7] for s in SESSIONS24 if s[6])        # the copies of the sessions that ended in the last 24 h
SESSIONS7 = {"open": (1, 0, 0), "ok": (6, 41, 173),     # neg: 168 hourly revisits of the last 48 h + 5 daily audits
             "interrupted": (1, 2, 0), "saturated": (0, 1, 0), "refused": (0, 0, 0),
             "budget": (0, 3, 0), "refused_auth": (0, 0, 0), "refused_size": (0, 0, 0), "refused_age": (0, 0, 0),
             "violation": (0, 0, 0), "inconsistent": (0, 1, 2)}


MEANING = {k: MEANING[k] for k in COV.STATUSES}          # the order of names.html
SESSIONS7 = {k: SESSIONS7[k] for k in COV.STATUSES}


def sessions_block():
    rows = []
    for st, (lv, rq, ng) in SESSIONS7.items():
        rows.append([W.lens("session_status", st), n(lv), n(rq), n(ng), MEANING[st]])
    cols = [C("Status", "key"), C("live", "num"), C("req", "num"), C("neg", "num"), C("What it covers", "words", k="covers")]
    return W.block("sessions7", "Sessions by status, 7 days",
                   W.table(cols, rows, form="list", size="mid", dense=True)
                   + W.more(a(f"{BASE}?view=sessions", "Every session")),
                   aside=f"since {W.day('2026-12-02')}", span=12,
                   source=W.src(["bb.session"], json=f"{JSON}/-/sessions?since=1796169600",
                                sql="SELECT method, status, count() AS sessions\nFROM bb.session\n"
                                    "WHERE relay_url = 'wss://relay.damus.io' AND started >= now() - INTERVAL 7 DAY\nGROUP BY method, status;"))


def summary():
    body = (header(S.RELAY, damus_facts(), JSON, [LIMITED, "No alert about this relay."])
            + tabs("summary")
            + numbers()
            + W.grid(health_block(), latest_checks(), seen_block(), soh_block(), history_block(), nip11_block(span=12), removals_block(),
                     delay_block(), sessions_block()))
    return W.Page("relay.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="a token holder, a healthy collected relay")


# ---------------------------------------------------------------- sub-views
def ms_of(stamp):
    """A UTC time "YYYY-MM-DD HH:MM:SSZ" as Unix milliseconds: the sort key of a row in a cursor."""
    return int(datetime.fromisoformat(stamp.rstrip("Z")).replace(tzinfo=timezone.utc).timestamp() * 1000)


def checks_view():
    items = [("open", 1758, "ok", None, None, 91, "10:38:12Z"), ("read", 1758, "ok", None, None, 131, "10:38:12Z"),
             ("http", 1758, "ok", None, None, 8, "10:38:12Z"), ("nip11", 1757, "ok", None, None, 212, "10:33:03Z"),
             ("open", 1752, "ok", None, None, 86, "10:08:09Z"), ("read", 1752, "ok", None, None, 128, "10:08:09Z"),
             ("open", 1746, "unknown", "monitor", "the canary failed on this round: the census side", None, "09:38:10Z"),
             ("read", 1746, "skip", "dependency", None, None, "09:38:10Z"),
             ("open", 1740, "ok", None, None, 90, "09:08:11Z"), ("read", 1740, "ok", None, None, 136, "09:08:11Z"),
             ("open", 1734, "fail", "http", "HTTP 503 without Retry-After, while 1 socket of this installation was open to the host", None, "08:38:09Z"),
             ("read", 1734, "skip", "dependency", None, None, "08:38:09Z"), ("http", 1734, "skip", "dependency", None, None, "08:38:09Z"),
             ("dns", 1731, "ok", None, None, 18, "08:20:41Z"), ("ssl", 1731, "ok", None, None, 74, "08:20:41Z")]
    rows = []
    for typ, rnd, st, reason, text, ms, at in items:
        na = '<span class="na">–</span>'          # no such value: an ok check has no reason, a skipped one no duration
        rows.append([d(typ), W.lens("check_status", st), d(rnd), d(reason) if reason else na,
                     q(ms, "ms") if ms else na, W.at(f"2026-12-09 {at}"), W.esc(text) if text else na])
    cols = [C("Check", "key"), C("Status", "state", r=True), C("Round", "val"), C("Reason", "val"), C("Duration", "num", k="duration"),
            C("At", "time", k="at"), C("Reason text", "words", k="text")]
    body = (header(S.RELAY, damus_facts(), f"{JSON}/-/checks")
            + tabs("checks")
            + W.filters([("check", [("all", f"{BASE}?view=checks", True, None)] + [(t, f"{BASE}?view=checks&type={t}", False, None) for t in
                                    ("open", "read", "write", "nip11", "http", "dns", "ssl", "net", "geo", "live")]),
                         ("since", [("24 h", f"{BASE}?view=checks&since=1796726537", True, None), ("7 d", f"{BASE}?view=checks&since=1796208137", False, None),
                                    ("30 d", f"{BASE}?view=checks&since=1794220937", False, None)])])
            + W.block("list", "Checks, newest first",
                      W.table(cols, rows, form="list", size="wide", dense=True)
                      + W.cap("The round 1734 <code>open</code> failed with HTTP 503 while the live socket of this installation "
                              "was open to the host: the round counts as <b>limited</b>, not failed, and the health stays.")
                      + W.pager(f"1–{len(items)}{SEP}newest first", f"{BASE}?view=checks&since=1796726537&cursor=" + W.cursor([ms_of("2026-12-09 " + items[-1][-1]), items[-1][0]], "e19b")),
                      aside="census rows, from this installation",
                      source=W.src([], json=f"{JSON}/-/checks?since=1796726537", words="the <code>checks</code> rows: no view", pg=True)))
    return W.Page("relay-checks.html", f"{BASE}?view=checks", "Checks of relay.damus.io", body, place="Relays", json=f"{JSON}/-/checks",
                  cli="bigbrotr relay show wss://relay.damus.io --checks", state="sub-view: checks")


def sessions_view():
    items = sorted(SESSIONS24, key=lambda it: it[5], reverse=True)[:10]      # page 1: the ten newest, by start
    rows = []
    for sid, meth, acc, tf, tt, st, en, found, miss, status in items:
        win = f'{W.day(tf)} to {W.day(tt)}' if tf else '<span class="muted">arrival time, not <code>created_at</code></span>'
        if status == "inconsistent":          # such a session writes t_from = t_to: the asked window is only in its filter
            win = f'nothing covered <span class="muted">(asked {W.day(tf)} to {W.day(tt)})</span>'
        # the date once when the session ends on the day it started
        ran = f'{W.at(st)}' + ((f' to {W.at(en)}' if en[:10] != st[:10] else f' to {d(en[11:])}') if en else " to now")
        counts = ([n(found), n(miss)] if status != "open" else      # an open session counts when it ends (api.md)
                  ['<span class="words muted">counts when it ends</span>', '<span class="na">–</span>'])
        rows.append([d(f"#{sid:,}"), W.lens("session_status", status), d(meth), d(acc), win, ran, *counts])
    cols = [C("Session", "key"), C("Status", "state", r=True), C("Method", "val"), C("Access", "val"), C("Window", "words", k="window"),
            C("Ran", "words", k="ran"), C("Found", "num"), C("Missing", "num")]
    body = (header(S.RELAY, damus_facts(), f"{JSON}/-/sessions")
            + tabs("sessions")
            + W.filters([("method", [("all", f"{BASE}?view=sessions", True, None)] + [(m, f"{BASE}?view=sessions&method={m}", False, None) for m in ("live", "req", "neg")]),
                         ("status", [("all", f"{BASE}?view=sessions", True, None)] + [(s, f"{BASE}?view=sessions&status={s}", False, None) for s in MEANING])])
            + W.block("list", "Sessions, newest first",
                      W.table(cols, rows, form="list", size="wide", dense=True)
                      + W.cap("A <code>req</code> or <code>neg</code> window is a span of <code>created_at</code>; a live session "
                              f"covers the time it read the socket. The hourly <code>neg</code> revisit reads the last {q(48, 'h')}; the <code>neg</code> audit <span class=\"d\">#{AUDIT_ID:,}</span> ended <code>inconsistent</code>: "
                              "a spot check found an id it called absent, so it covers nothing and is asked again.")
                      + W.pager(f"1–{len(items)}{SEP}newest first", f"{BASE}?view=sessions&limit=10&cursor=" + W.cursor([ms_of(items[-1][5]), items[-1][0]], "7c40")),
                      source=W.src(["bb.session"], json=f"{JSON}/-/sessions",
                                   sql="SELECT id, method, access, t_from, t_to, started, ended, found, missing, status\n"
                                       "FROM bb.session\nWHERE relay_url = 'wss://relay.damus.io'\nORDER BY started DESC\nLIMIT 10;")))
    return W.Page("relay-sessions.html", f"{BASE}?view=sessions", "Sessions of relay.damus.io", body, place="Relays",
                  json=f"{JSON}/-/sessions", cli="bigbrotr relay show wss://relay.damus.io --sessions", state="sub-view: sessions")


DOC = """{
  "name": "damus.io",
  "description": "Damus strfry relay",
  "pubkey": "32e1827635450ebb3c5a7d12c1f8e7b2b514439ac10a67eef3d9fd9c5c68e245",
  "contact": "mailto:relay@damus.io",
  "supported_nips": [11, 42, 45, 50, 77],
  "software": "git+https://github.com/hoytech/strfry.git",
  "version": "1.0.4",
  "limitation": {
    "max_limit": 500,
    "max_message_length": 131072,
    "auth_required": false,
    "payment_required": false,
    "restricted_writes": false
  },
  "retention": [
    { "kinds": [1, 7], "time": 7776000 },
    { "time": 31536000 }
  ]
}"""


def docs_view():
    versions = [("4f1c…77d0", "2026-11-30 06:12:40Z", NIP11_AT, "current"),
                ("a83b…c2f4", "2026-06-02 11:40:09Z", "2026-11-30 05:42:38Z", ""),
                ("0d6e…19ab", "2026-01-02 08:03:12Z", "2026-06-02 11:10:07Z", "")]
    # the current version is the selected row: the line at its left says so, no column of dashes
    rows = [{"cells": [d(s) + (' <span class="words muted">current</span>' if w else ""), W.at(f), W.at(l)], "sel": bool(w)}
            for s, f, l, w in versions]
    cols = [C("sha256", "key"), C("First fetched", "time", k="first fetched"), C("Last fetched", "time", k="last fetched")]
    diff = [("supported_nips", "[11, 42, 45, 50]", "[11, 42, 45, 50, 77]"),
            ("version", '"1.0.2"', '"1.0.4"'),
            ("retention", "not in the document", '[{"kinds": [1, 7], "time": 7776000}, {"time": 31536000}]')]
    cv = lambda v: '<span class="muted">not in the document</span>' if v == "not in the document" else f'<code class="any">{W.esc(v)}</code>'  # noqa: E731
    drows = [[f"<code>{k}</code>", cv(o), cv(nw)] for k, o, nw in diff]
    dcols = [C("Field", "key"), C("Before, a83b…c2f4", "words", k="before"), C("Now, 4f1c…77d0", "words", k="now")]
    body = (header(S.RELAY, damus_facts(), f"{JSON}/-/docs")
            + tabs("docs")
            + W.grid(
                W.block("doc", "The current document",
                        W.say(f"As the relay serves it at <code>https://relay.damus.io</code> with "
                              "<code>Accept: application/nostr+json</code>, shown as escaped text. Declared, not measured.")
                        + f'<pre class="code"><code>{W.esc(DOC)}</code></pre>',
                        aside=f"fetched {W.at(NIP11_AT)}", span=7,
                        source=W.src(["bigbrotr.docs"], json=f"{JSON}/-/docs/4f1c9a2e77d0", sql="SELECT d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\nWHERE h.relay_url = 'wss://relay.damus.io'\nORDER BY h.day DESC\nLIMIT 1;")),
                W.block("diff", f"What changed on {W.day('2026-11-30')}",
                        W.table(dcols, drows, form="list", size="", dense=True)
                        + W.cap("Fields the relay changed between the two versions; volatile fields left out."),
                        span=5, source=W.src(["bigbrotr.docs"], json=f"{JSON}/-/docs", sql="SELECT DISTINCT d.sha256, d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\nWHERE h.relay_url = 'wss://relay.damus.io'\nORDER BY d.first_at DESC;")),
                W.block("versions", "Versions",
                        W.table(cols, rows, form="list", size="", dense=True),
                        span=12, source=W.src(["bigbrotr.docs"], json=f"{JSON}/-/docs", sql="SELECT DISTINCT d.sha256, d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\nWHERE h.relay_url = 'wss://relay.damus.io'\nORDER BY d.first_at DESC;"))))
    return W.Page("relay-docs.html", f"{BASE}?view=docs", "NIP-11 documents of relay.damus.io", body, place="Relays",
                  json=f"{JSON}/-/docs", state="sub-view: NIP-11 documents")


# ---------------------------------------------------------------- states
BG = "wss://relay.nostr.bg"
BG_PATH = W.relay_path(BG)
BG_JSON = "/v1/relays/wss/relay.nostr.bg"
RB, OB, RDB = _health(9, refused_from=datetime(2026, 12, 2, tzinfo=UTC), open_ms=214, read_ms=260)
CHARTS["relay-health-bg"] = {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-bg", "asof": S.AS_OF,
                             "data": {"days": DAYS, "rounds": RB, "open": OB, "read": RDB, "relay": "relay.nostr.bg",
                                      "stopped": "census stopped: unknown", "gap_words": "refused: no time",
                                      "below": "UTC days, 2026 · from 12-02 every attempt refused; the host paused between them",
                                      "caption": "Census rounds of relay.nostr.bg per day, as shares of the rounds attempted. From 2026-12-02 the relay "
                                                 "answers every new connection with HTTP 429: the host is paused, up to 6 h, so the census "
                                                 "tries about 4 times a day. Refused rounds are not judged; the health stays as it was."}}
API["relay-health-bg"] = (f"{BG_JSON}/-/checks?since=1794268800",
                           "SELECT day, rounds, answered, open_ms_p50, read_ms_p50\nFROM bb.relay_health_day\n"
                           "WHERE relay_url = 'wss://relay.nostr.bg' AND day >= today() - 30\nORDER BY day;")


BG_ROW = S.ROW[BG]
NEXT_TRY = "2026-12-09 11:12:10Z"            # the end of the host pause: 6 h after the last refused attempt


def bg_checks():
    rows = [
        ["open", W.lens("check_status", "skip"), W.at("2026-12-09 10:38:12Z"),
         f'{d("monitor")}: host paused until {W.at(NEXT_TRY)}', "relay"],
        ["read", W.lens("check_status", "skip"), W.at("2026-12-09 10:38:12Z"), f'{d("monitor")}: host paused', "relay"],
        ["open", W.lens("check_status", "fail"), W.at("2026-12-09 05:12:10Z"),
         f'the last attempt{SEP}{d("http")}: HTTP {d(429)}, no Retry-After{SEP}server {d("nginx")}', "relay"],
        ["nip11", W.lens("check_status", "ok"), W.at("2026-12-01 23:32:11Z"), f'strfry {d("0.9.6")}{SEP}fetched before the refusals', "relay"],
        ["dns", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'A {d("198.51.100.23")}{SEP}AAAA none',
         '<span class="muted">shared by the host</span>'],
    ]
    return W.block("checks", "Latest checks",
                   W.table(CHECK_COLS, [[d(r[0])] + r[1:] for r in rows], form="list", size="mid", dense=True)
                   + W.cap("During the pause the census writes <code>skip</code> with reason <code>monitor</code> and "
                           "opens no connection to the host."),
                   aside="the host is paused", span=12,
                   source=W.src(["bb.relay_check_latest"], json=f"{BG_JSON}/-/checks?limit=50",
                                sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{BG}'\nORDER BY type;"))


# the days before the refusals hold what was seen; from 2026-12-02 no session opens: hatched, never zero
_BG_KNOWN = sum(1 for x in SEEN_X if x < datetime(2026, 12, 2, tzinfo=UTC))
BG_DAYS = _to_total(_days(11, BG_ROW["events_30d"] / _BG_KNOWN)[:_BG_KNOWN], BG_ROW["events_30d"]) + [None] * (len(SEEN_X) - _BG_KNOWN)
CHARTS["relay-days-bg"] = {"form": "columns", "src": ["bb.relay_day"], "api": "relay-days-bg", "asof": S.AS_OF,
                           "data": {"days": SEEN_X, "values": BG_DAYS, "what": "Events seen on relay.nostr.bg per created_at day",
                                    "above": "events, seen by this installation", "below": "`created_at` day (UTC), 2026; hatched: refused, no session since 12-02",
                                    "missing": "refused: no session since 2026-12-02",
                                    "tip": "events", "col_day": "Day", "col_value": "Events", "height": 96}}
API["relay-days-bg"] = (BG_JSON,
                        "SELECT day, n AS events\nFROM bb.relay_day\nWHERE relay_url = 'wss://relay.nostr.bg' AND day >= today() - 30\nORDER BY day;")


def bg_seen():
    return W.block("seen", "Events seen, 30 days", W.chart("relay-days-bg"),
                   aside=f"complete to {W.day(S.COMPLETE_TO)}", span=12)


def bg_nip11():
    lim = W.facts([("declared NIPs", d("11 77")), ("tested NIPs", d("11")), ("<code>max_limit</code>", d(500)),
                   ("<code>auth_required</code>", d("false")), ("<code>retention</code>", '<span class="muted">not declared</span>')])
    return W.block("nip11", "NIP-11 document", lim, aside=f"fetched {W.at('2026-12-01 23:32:11Z')}", span=12,
                   source=nip11_src(BG, BG_JSON))


def bg_removals():
    unx, aud = BG_ROW["removals"]
    rows = [[d(S.MONTH), n(0), n(214), n(18), n(0), n(0), n(unx), n(0), W.big(aud),
             f'<span title="{unx:,} of {aud:,} ids audited">{small_pct(unx / aud)}</span>']]
    cols = [C("Month", "key"), C("Retention", "num"), C("Superseded", "num"), C("Deleted", "num"), C("Expired", "num"),
            C("Not classifiable", "num"), C("Unexplained", "num"), C("Back", "num"), C("Ids audited", "num"), C("Unexplained share", "num")]
    return W.block("removals", "Removals",
                   W.table(cols, rows, form="compare", dense=True)
                   + W.cap(f"The audit of {d(S.MONTH)} ran on the windows read before the refusals."),
                   aside="after an audit", span=12,
                   source=W.src(["bb.relay_removal_month"], json=f"/v1/stats/relays/wss/relay.nostr.bg?since={S.MONTH}&until={S.MONTH}",
                                sql=f"SELECT *\nFROM bb.relay_removal_month\nWHERE relay_url = '{BG}' AND month = 202611;"))


def refused_gaps():
    """The blocks of a collected relay that have nothing new while it refuses: what is missing, why, what to do."""
    gone = W.unknown(f"nothing since {W.day('2026-12-02')}")
    body = (W.table([C("Block", "words"), C("Now", "state", k="now", cls="br"), C("Why", "words", br=True)], [
                ["Events seen, 30 days", gone, "no session reads: every try of collect ends <code>refused</code> at the "
                                               "connection; the events before stay counted"],
                ["Arrival delay of copies", gone, "no live copy arrives, so there is no delay to measure"],
                ["Sessions", gone, f"each try ends <code>refused</code> and covers nothing; the last ones are on {a(BG_PATH + '?view=sessions', 'Sessions')}"]],
                    form="list", size="mid", dense=True)
            + W.say(f"Nothing to do on this side: the census tries again when the host pause ends (next try at "
                    f"{W.at(NEXT_TRY)}). If every round stays refused until {W.day('2027-01-01')}, 30 days after the first, the relay "
                    "becomes <code>dormant</code>; one answered "
                    "round ends the run."))
    return W.block("gaps", "While it refuses", body, aside="what is missing, why, what to do", span=12,
                   source=W.src(["bb.session"], json=f"{BG_JSON}/-/sessions",
                                sql=f"SELECT id, method, status, started, ended\nFROM bb.session\nWHERE relay_url = '{BG}'\n"
                                    "ORDER BY started DESC\nLIMIT 10;"))


def refused():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             W.unknown(f'refuses this installation since {W.day("2026-12-02")}{SEP}next try at {W.at(NEXT_TRY)}'),
             d("clearnet"), "collected: <code>history</code>, method <code>req</code>",
             f'known since {W.day("2023-02-14")}, discovered in a relay list']
    words = [f"Every new connection gets HTTP 429. A refusal never changes the health: the census does not judge a relay "
             f"that refuses it. If every round stays refused until {W.day('2027-01-01')}, the relay becomes "
             "<code>dormant</code>."]
    dn = lambda s: f'<span class="d nowrap">{s}</span>'      # noqa: E731
    back = W.notice("note", f"Events before {dn('2023-07')}: unknown, not zero",
                    f"No history session has covered {dn('2020-01')} to {dn('2023-06')} on this relay yet (queued, "
                    f'<span class="nowrap">position {d(212)} of {n(COV.QUEUE)}</span>). '
                    f"{d(0)} sightings in that range means “not asked”, not “absent”.")
    soh_events, share, (yes, no, unk) = BG_ROW["soh"]
    unx, aud = BG_ROW["removals"]
    census = W.figs([
        ("Open, median of 24 h", W.unknown("no ok open check"), f"the {n(4)} attempts of 24 h were refused: HTTP {d(429)}, "
                                                                 f"no Retry-After, server {d('nginx')}"),
        ("Open success, 7 days", f'{n(0)} <span class="unit">of</span> {n(26)}',
         f"rounds attempted; {n(0)} limited, {n(26)} refused, {n(0)} unknown are left out; the other rounds skipped while the host was paused"),
        ("Live session", f'<span class="state none w">{W.signs.state_sign("none")}none open</span>', "collect waits for the pause of the host"),
        ("Copies, 24 h", n(0), f'every try refused{SEP}since the start {W.big(38_402_117)}{SEP}rejected {n(0)}'),
    ], "From the census and collect")
    record = W.figs([
        ("Seen in 30 days", a("#seen", W.big(BG_ROW["events_30d"])), f"by this installation, all before {W.day('2026-12-02')}"),
        (f"Seen only here, {d(S.MONTH)}",
         a("#seen", f'<span title="{soh_events:,} events: author declares the relay {yes:,} · does not {no:,} · unknown {unk:,}">{W.pct(share)}</span>'),
         f'{n(soh_events)} events{SEP}of {n(S.RELAYS_COVERED)} covering'),
        (f"Unexplained, {d(S.MONTH)}", a("#removals", small_pct(unx / aud)), f'{n(unx)} copies of {W.big(aud)} ids audited'),
        ("History covered", a("#history", W.pct(COV.history_of(BG)[1])),
         f'<code>req</code> from {W.day(COV.history_of(BG)[0])}{SEP}last session {W.lens("session_status", "refused")}'),
    ], "From the record")
    body = (header(BG, facts, BG_JSON, words)
            + tabs("summary", BG_PATH)
            + W.block("numbers", "In numbers", census + record, aside=f"as of {W.asof()}",
                      source=nums_src(BG, BG_JSON))
            # the order of every relay page; the block of this state leads
            + W.grid(refused_gaps(), health_block("relay-health-bg", url=BG), bg_checks(), bg_seen(),
                     history_block(BG, extra=back, span=12), bg_nip11(), bg_removals()))
    return W.Page("relay-refused.html", BG_PATH, "Relay relay.nostr.bg", body, place="Relays", json=BG_JSON,
                  cli=f"bigbrotr relay show {BG}", state="a relay that refuses this installation")


DORMANT = "wss://relay.nostrich.de"
DORMANT_PATH = W.relay_path(DORMANT)
DORMANT_JSON = "/v1/relays/wss/relay.nostrich.de"


def dormant_seen():
    return W.block("seen", "Events seen",
                   W.figs([("Seen in 30 days", W.unknown("not collected"), "collect contacts only active relays"),
                           ("Last sighting", W.day("2026-11-05"), f"at {d('13:29:58Z')}, live session {d('#80,402,114')}")], "Events seen")
                   + W.say(f"The stored sightings stay: {W.big(2_402_118)} events were seen on this relay before it went "
                           "dormant."),
                   span=12, source=W.src(["bb.relay_day"], json=f"/v1/stats/relays/wss/relay.nostrich.de?since=2026-11&until=2026-11",
                                        sql=f"SELECT day, n AS events\nFROM bb.relay_day\nWHERE relay_url = '{DORMANT}'\nORDER BY day DESC\nLIMIT 30;"))


def dormant_nip11():
    lim = W.facts([("declared NIPs", d("1 11 42")), ("tested NIPs", '<span class="words">none: the latest <code>nip11</code> check failed</span>'), ("<code>max_limit</code>", d(500)),
                   ("<code>auth_required</code>", d("false"))])
    return W.block("nip11", "NIP-11 document", lim + W.cap("The last document fetched. The daily re-check fetches it again; it fails while DNS fails."),
                   aside=f"fetched {W.at('2026-11-05 07:30:04Z')}", span=12,
                   source=nip11_src(DORMANT, DORMANT_JSON))


def dormant_history():
    windows = [("2023-04-01", "2026-11-05", "ok")]
    rows = [[d("req"), COV.band(windows, f"{DORMANT} req: history on created_at", "hist-nostrich-req"),
             W.pct(COV.covered_share(windows)), '<span class="muted">none</span>',
             '<span class="muted">nothing queued while dormant</span>']]
    return W.block("history", "History coverage",
                   COV.key() + W.table(HIST_COLS, rows, form="list", size="wide", dense=True)
                   + W.cap("The windows asked before the relay went dormant. A dormant relay gets no new window."),
                   aside=f"on <code>created_at</code>, {d('2020')} to now", span=12,
                   source=W.src(["bb.coverage(relay_url, method, access)"], json=f"/v1/coverage?relay={DORMANT}",
                                sql=f"SELECT t_from, t_to, sessions\nFROM bb.coverage('{DORMANT}', 'req', 'anon')\nORDER BY t_from;"))


def dormant_removals():
    rows = [[d("2026-10"), n(0), n(1_204), n(88), n(0), n(0), n(12), n(0), W.big(1_880_402),
             f'<span title="12 of 1,880,402 ids audited">{small_pct(12 / 1_880_402)}</span>']]
    cols = [C("Month", "key"), C("Retention", "num"), C("Superseded", "num"), C("Deleted", "num"), C("Expired", "num"),
            C("Not classifiable", "num"), C("Unexplained", "num"), C("Back", "num"), C("Ids audited", "num"), C("Unexplained share", "num")]
    return W.block("removals", "Removals",
                   W.table(cols, rows, form="compare", dense=True)
                   + W.cap(f"The last audit, of {d('2026-10')}. No audit runs while the relay is dormant."),
                   aside="after an audit", span=12,
                   source=W.src(["bb.relay_removal_month"], json="/v1/stats/relays/wss/relay.nostrich.de?since=2026-10&until=2026-10",
                                sql=f"SELECT *\nFROM bb.relay_removal_month\nWHERE relay_url = '{DORMANT}' AND month = 202610;"))


def dormant():
    facts = [f'state {W.lens("relay_state", "dormant")} (down since {W.day("2026-11-05")})',
             '<span class="muted">no health word: health is judged only for an active relay</span>',
             d("clearnet"), "not collected while dormant: collect contacts only active relays",
             f'known since {W.day("2023-04-02")}, discovered in a relay list']
    # the daily re-check: open, nip11, dns and ssl together (census.md); dns fails, so the others fail with its reason
    why = f'{d("dns")}: no A or AAAA record'
    rows = []
    for day_, sec in (("2026-12-09", "14"), ("2026-12-08", "11"), ("2026-12-07", "09")):
        at = W.at(f"{day_} 06:00:{sec}Z")
        rows += [["open", W.lens("check_status", "fail"), at, why, "relay"],
                 ["nip11", W.lens("check_status", "fail"), at, why, "relay"],
                 ["dns", W.lens("check_status", "fail"), at, f'{d("dns")}: no A or AAAA record',
                  '<span class="muted">shared by the host</span>']]
    nums = W.figs([
        ("Last answered round", W.day("2026-11-05"), f"at {d('13:30:02Z')}; {d('dormant')} 7 days later, {W.day('2026-11-12')}"),
        ("Re-check", f'{n(1)} <span class="unit">a day</span>', "one answered round makes it active"),
    ], "From the census")
    body = (header(DORMANT, facts, DORMANT_JSON)
            + tabs("summary", DORMANT_PATH)
            + W.block("numbers", "In numbers", nums, aside=f"as of {W.asof()}", source=W.src(["bb.relay"], json=DORMANT_JSON,
                                                                                                   sql=f"SELECT url, state, state_reason, health\nFROM bb.relay\nWHERE url = '{DORMANT}';"))
            + W.grid(W.block("checks", "Re-checks, newest first", W.table(CHECK_COLS, [[d(r[0])] + r[1:] for r in rows], form="list",
                                                                            size="mid", dense=True),
                             aside="once a day", span=12,
                             source=W.src([], json=f"{DORMANT_JSON}/-/checks?since={1796812937 - 7 * 86400}",
                                          words="the <code>checks</code> rows: no view", pg=True)))
            + W.grid(dormant_seen(), dormant_history(), dormant_nip11(), dormant_removals()))     # the order of every relay page
    return W.Page("relay-dormant.html", DORMANT_PATH, "Relay relay.nostrich.de", body, place="Relays", json=DORMANT_JSON,
                  cli=f"bigbrotr relay show {DORMANT}", state="a dormant relay: down for 7 days")


def stale():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             f'health {W.unknown("unknown")}{SEP}last round at {W.at("2026-12-09 08:51:40Z")}',
             d("clearnet"), f'collected: <code>live</code> and <code>history</code>, method <code>neg</code>',
             f'known since {W.day("2024-03-11")}, discovered in an event',
             f'aliases {a("/relays/wss/relay.damus.io/nostr", d("/nostr"))} and {d("/inbox")}']
    note = W.notice("warn", "The census is behind: health unknown",
                    f"The last census round ended {q(1, 'h')} {q(51, 'min')} ago, more than 3 round intervals ({q(1, 'h')} {q(30, 'min')}). "
                    "A health word that old is not shown as current: it reads <code>unknown</code> until a new round ends. "
                    "The live socket of collect still delivers.",
                    ways=["bigbrotr census status", "docker compose ps census"])
    nums = W.figs([
        ("Open, median of 24 h", q(88, "ms"), f'last measured {d("08:38Z")}'),
        ("Open success, 7 days", f'{n(328)} <span class="unit">of</span> {n(332)}', f'rounds attempted; {n(2)} limited, {n(0)} refused, {n(2)} unknown are left out'),
        ("Live session", d(f"#{LIVE_ID:,}"), f'since {d("04:20Z")}{SEP}sockets: live {d(1)}, history {d(0)}'),
        ("Copies, 24 h", n(COPIES24), f'since the start {W.big(352_118_407)}{SEP}rejected {n(0)}'),
    ], "From the census and collect")
    body = (header(S.RELAY, facts, JSON) + note                 # the notice of this state first, then the words
            + W.say(LIMITED) + W.say("No alert about this relay: the census being behind is said above.") + tabs("summary")
            + W.block("numbers", "In numbers", nums + record_figs(), aside=f"as of {W.asof()}",
                      source=nums_src(S.RELAY, JSON))
            + W.grid(health_block("relay-health-damus-stale"), latest_checks(late=True), seen_block(), soh_block(), history_block(), nip11_block("2026-12-09 08:33:03Z", span=12),
                     removals_block(), delay_block(), sessions_block()))
    return W.Page("relay-stale.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="the census is behind: health unknown")


KNOWN = "ws://mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion"
KNOWN_PATH = W.relay_path(KNOWN)
KNOWN_JSON = "/v1/relays/ws/mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion"
RK, OK_, RDK = _health(13, open_ms=2610, read_ms=880)
RK = [None if r is None else {**r, "answered": r["answered"] + r["limited"], "limited": 0} for r in RK]   # no collect socket: no limited round
CHARTS["relay-health-known"] = {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-known", "asof": S.AS_OF,
                                "data": {"days": DAYS, "rounds": RK, "open": OK_, "read": RDK, "relay": "mlzqqphw…te63hyzr.onion",
                                         "stopped": "census stopped: unknown", "below": NOTE_BELOW,
                                         "caption": "Census rounds of the relay per day, through Tor, from this installation."}}
API["relay-health-known"] = (f"{KNOWN_JSON}/-/checks?since=1794268800",
                              "SELECT day, rounds, answered, open_ms_p50, read_ms_p50\nFROM bb.relay_health_day\n"
                              f"WHERE relay_url = '{KNOWN}' AND day >= today() - 30\nORDER BY day;")


def known_checks():
    rows = [["open", W.lens("check_status", "ok"), W.at("2026-12-09 10:41:02Z"), f'{q("2,610", "ms")}{SEP}through a Tor circuit{SEP}tcp {q("2,340", "ms")} (the proxy CONNECT answer), '
             f'upgrade {q(270, "ms")}; no DNS, no TLS on <code>ws</code>', "relay"],
            ["read", W.lens("check_status", "ok"), W.at("2026-12-09 10:41:02Z"), f'{q(880, "ms")}{SEP}{d(1)} event before EOSE', "relay"],
            ["write", W.lens("check_status", "skip"), '<span class="na">–</span>', "write probe off (<code>[census] write_probe = false</code>)", "relay"],
            ["nip11", W.lens("check_status", "ok"), W.at("2026-12-09 10:11:40Z"), f'nostr-rs-relay {d("0.9.0")}{SEP}0 conformance errors (rules v1)', "relay"],
            ["http", W.lens("check_status", "ok"), W.at("2026-12-09 10:41:02Z"), f'{d(101)} on upgrade', "relay"]]
    return W.block("checks", "Latest checks",
                   W.table(CHECK_COLS, [[d(r[0])] + r[1:] for r in rows], form="list", size="mid", dense=True)
                   + W.cap("An onion address has no DNS name, no TLS certificate and no IP address: <code>dns</code>, "
                           "<code>ssl</code>, <code>net</code> and <code>geo</code> do not run on Tor."),
                   aside=f"pace: every {q(30, 'min')}", span=12,
                   source=W.src(["bb.relay_check_latest"], json=f"{KNOWN_JSON}/-/checks?limit=50",
                                sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{KNOWN}'\nORDER BY type;"))


def known_nip11():
    lim = W.facts([("declared NIPs", d("1 11 42 77")),
                   ("tested NIPs", f'{d("11")} <span class="note">what this installation saw work; NIP-77 needs a collect session</span>'),
                   ("<code>max_limit</code>", d(300)), ("<code>auth_required</code>", d("false")),
                   ("<code>payment_required</code>", d("false")), ("<code>retention</code>", '<span class="muted">not declared</span>')])
    return W.block("nip11", "NIP-11 document", lim + W.more(a(f"{KNOWN_PATH}?view=docs", "The document as text, and its versions")),
                   aside=f"fetched {W.at('2026-12-09 10:11:40Z')}", span=12, source=nip11_src(KNOWN, KNOWN_JSON))


def not_collected():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             f'health {W.lens("relay_health", "up")} <span class="muted">from this installation</span>',
             d("tor"), "<b>not collected</b>: known and validated, this installation does not collect from it",
             f'known since {W.day("2026-08-19")}, discovered in a relay list']
    nums = W.figs([
        ("Open, median of 24 h", q("2.6", "s"), f'read {q(880, "ms")}{SEP}through a Tor circuit'),
        ("Open success, 7 days", f'{n(333)} <span class="unit">of</span> {n(336)}', f'rounds attempted; {n(0)} limited, {n(0)} refused, {n(3)} unknown are left out'),
        ("Live session", W.unknown("not collected"), ""),
        ("Copies", W.unknown("not collected"), ""),
    ], "From the census")
    gone = W.notice("note", "Events seen, removals, history: not collected",
                    "This installation knows this relay and does not collect from it, so it has no sightings, sessions or "
                    "audits here. That is “not collected”, not “empty”.")
    body = (header(KNOWN, facts, KNOWN_JSON)
            + gone + tabs("summary", KNOWN_PATH)
            + W.block("numbers", "In numbers", nums, aside=f"as of {W.asof()}", source=W.src(["bb.relay_check_latest"], json=KNOWN_JSON,
                                                                                                     sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{KNOWN}';"))
            + W.grid(health_block("relay-health-known", "through Tor", url=KNOWN), known_checks(), known_nip11()))
    return W.Page("relay-not-collected.html", KNOWN_PATH, "Relay mlzqqphw…te63hyzr.onion", body, place="Relays", json=KNOWN_JSON,
                  cli=f"bigbrotr relay show {KNOWN}", state="a known relay, not collected")


MONITOR = W.MONITOR


def monitor_only():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             f'health {W.lens("relay_health", "up")} <span class="muted">from this installation</span>',
             d("clearnet"), f"<b>not collected</b>: this installation runs only the census",
             f'known since {W.day("2024-03-11")}, discovered in an event']
    census = W.figs([
        ("Open, median of 24 h", q(88, "ms"), f'read {q(131, "ms")}{SEP}{n(47)} checks, from this installation'),
        ("Open success, 7 days", f'{n(333)} <span class="unit">of</span> {n(336)}',
         f'rounds attempted; {n(0)} limited, {n(0)} refused, {n(3)} unknown are left out'),
        ("Live session", W.unknown("not collected"), "this installation runs only the census"),
        ("Copies", W.unknown("not collected"), "this installation runs only the census"),
    ], "From the census")
    record = W.notice("note", "Events seen, seen only here, removals, history: not collected",
                      "<code>collection.roles</code> is <code>[\"census\"]</code> in <code>/v1/meta</code>: this installation "
                      "asks no relay for events, so it has no sightings, sessions or audits. The census checks every relay.",
                      ways=W.MONITOR_WAYS)
    body = (header(S.RELAY, facts, JSON)
            + record + tabs("summary")
            + W.block("numbers", "In numbers", census, aside=f"as of {W.asof()}", source=W.src(["bb.relay_check_latest"], json=JSON,
                                                                                               sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{S.RELAY}';"))
            + W.grid(health_block("relay-health-damus-census"), latest_checks(span=12), nip11_block(tested="11 42", span=12)))
    return W.Page("relay-monitor-only.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="monitor only: the census, no collection",
                  disabled=W.MONITOR_OFF)


def alias():
    url = "wss://relay.damus.io/nostr"
    body = (W.title("Relay", ent=W.esc(url), json="/v1/relays/wss/relay.damus.io/nostr")
            + W.lede(f'Alias of {W.relay(S.RELAY)}, tested on {W.day("2026-11-19")}.')
            + W.src(["bb.relay"], json="/v1/relays/wss/relay.damus.io/nostr",
                    sql="SELECT url, alias_of_url\nFROM bb.relay\nWHERE url = 'wss://relay.damus.io/nostr';"))
    return W.Page("relay-alias.html", "/relays/wss/relay.damus.io/nostr", "Relay relay.damus.io/nostr", body, place="Relays",
                  json="/v1/relays/wss/relay.damus.io/nostr", cli=f"bigbrotr relay show {url}", state="an alias address")


def pages():
    return [summary(), checks_view(), sessions_view(), docs_view(), refused(), stale(), not_collected(), dormant(), monitor_only(), alias()]
