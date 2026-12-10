"""The relay page (`/relays/{scheme}/{host}[/path]`): is it healthy, what do I have from it, which copies did it stop
serving and why, how much do I know of it (web.md#relay). Sub-views by `?view=`: checks, sessions, docs.

Files: relay.html, relay-checks.html, relay-sessions.html, relay-docs.html; the states relay-refused.html (a relay
that refuses this installation), relay-stale.html (the census is behind: health unknown), relay-not-collected.html
(a known relay, not collected), relay-dormant.html (down for 7 days), relay-alias.html (an alias address).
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
            tries = 12 if day == refused_from else (2 if i == len(DAYS) - 1 else 4)
            r = {"answered": 0, "limited": 0, "refused": tries, "failed": 0, "unknown": 0}
        else:
            if f"{day:%m-%d}" == "11-27":
                r["failed"], r["answered"] = 3, total - 3          # three timeouts in a row: flaky, then up again
            if f"{day:%m-%d}" == "12-08":
                r["limited"], r["answered"] = 2, total - 2         # new connections refused while the socket delivers
            if f"{day:%m-%d}" == "12-06":
                r["unknown"], r["answered"] = 3, total - 3         # the canary failed: the census side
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
API = {  # the JSON and SQL of the charts of this module (chart_data reads it)
    "relay-health-damus": (f"{JSON}/-/checks?since=1794268800",
                           "SELECT day, rounds, answered, open_ms_p50, read_ms_p50\nFROM bb.relay_health_day\n"
                           "WHERE relay_url = 'wss://relay.damus.io' AND day >= today() - 30\nORDER BY day;"),
}


def _days(seed, mean):
    rnd = random.Random(seed)
    return [int(mean + rnd.gauss(0, mean * 0.06) + (mean * 0.08 if dd.weekday() >= 5 else 0)) for dd in DAYS[:-1]]


SEEN_DAYS = _days(5, DAMUS["events_30d"] / 29)
CHARTS["relay-days-damus"] = {"form": "columns", "src": ["bb.relay_day"], "api": "relay-days-damus", "asof": S.AS_OF,
                              "data": {"days": DAYS[:-1], "values": SEEN_DAYS, "what": "Events seen on relay.damus.io per created_at day",
                                       "above": "events (M), seen by this installation", "below": "created_at day (UTC), 2026",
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
            "clearnet",
            f'collected: <code>live</code> and <code>history</code>, method <code>neg</code>',
            f'known since {W.day("2024-03-11")}, discovered in an event',
            f'aliases {a("/relays/wss/relay.damus.io/nostr", d("/nostr"))} and {d("/inbox")}']


LIMITED = ("<b>limited</b> 2 rounds in 24 h: new connections fail while the sockets of this installation get answers "
           "(HTTP 503 without Retry-After). The health stays as it was.")


def numbers():
    census = W.figs([
        ("Open, median of 24 h", q(88, "ms"), f'read {q(131, "ms")}{SEP}{n(48)} checks, from this installation'),
        ("Open success, 7 days", f'{n(331)} <span class="unit">of</span> {n(336)}',
         f'rounds attempted; {n(2)} limited, {n(0)} refused, {n(3)} unknown are left out'),
        ("Live session", d("4118022"), f'since {d("04:20Z")}{SEP}sockets: live {d(1)}, history {d(1)}'),
        ("Copies, 24 h", n(544_918), f'since the start {W.big(171_733_207)}{SEP}rejected {n(0)}'),
    ], "From the census and collect")
    soh_events, share, _ = DAMUS["soh"]
    unexpl, audited = DAMUS["removals"]
    record = W.figs([
        ("Seen in 30 days", a("#seen", W.big(DAMUS["events_30d"])), "by this installation"),
        (f"Seen only here, {d(S.MONTH)}", a("#seen", W.pct(share)), f'{n(soh_events)} events{SEP}of {n(S.RELAYS_COVERED)} covering'),
        (f"Unexplained, {d(S.MONTH)}", a("#removals", small_pct(unexpl / audited)), f'{n(unexpl)} copies of {W.big(audited)} ids audited'),
        ("History covered", a("#history", W.pct(COV.history_of(S.RELAY)[1], 0)),
         f'<code>req</code> from {W.day(COV.history_of(S.RELAY)[0])}{SEP}last session {W.lens("session_status", "ok")}'),
    ], "From the record")
    return W.block("numbers", "In numbers", census + record, aside=f"as of {d('10:42Z')}",
                   source=W.src(["bb.relay_check_latest", "bb.relay_day", "bb.seen_only_here", "bb.relay_removal_month"], json=JSON,
                                sql="SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = 'wss://relay.damus.io';"))


def health_block(name="relay-health-damus"):
    return W.block("health", "Health, 30 days", W.chart(name),
                   aside="from this installation, v4 and v6", span=12)


def checks_rows(late=False):
    """The latest check of each type. late: the census stopped after its round of 08:51:40Z, so no row is newer."""
    shared = '<span class="muted">shared by the host</span>'
    rnd, doc = ("08:51:40Z", "08:46:31Z") if late else ("10:38:12Z", "10:33:03Z")
    rows = [
        ["open", W.lens("check_status", "ok"), W.at(f"2026-12-09 {rnd}"),
         f'{q(91, "ms")}{SEP}v4 {d("203.0.113.45")}{SEP}tcp {q(61, "ms")}, tls {q(22, "ms")}, upgrade {q(8, "ms")}; dns apart, {q(18, "ms")}'
         f'{SEP}TCP v4 {d("ok")}, v6 none (no AAAA record)', "relay"],
        ["read", W.lens("check_status", "ok"), W.at(f"2026-12-09 {rnd}"), f'{q(131, "ms")}{SEP}{d(1)} event before EOSE', "relay"],
        ["write", W.lens("check_status", "skip"), W.at(f"2026-12-09 {rnd}"), "write probe off (<code>write_probe = false</code>)", "relay"],
        ["nip11", W.lens("check_status", "ok"), W.at(f"2026-12-09 {doc}"), f'strfry {d("1.0.4")}{SEP}0 conformance errors (rules v1)', "relay"],
        ["http", W.lens("check_status", "ok"), W.at(f"2026-12-09 {rnd}"), f'{d(101)} on upgrade{SEP}server {d("nginx/1.26.2")}', "relay"],
        ["dns", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'A {d("203.0.113.45")}{SEP}AAAA none', shared],
        ["ssl", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'verify {d("ok")}{SEP}Let\'s Encrypt{SEP}valid until {W.day("2027-01-28")}', shared],
        ["net", W.unknown("not measured by this installation"), "", "no ASN database: <code>[census] asn_database</code> is empty", "address"],
        ["geo", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'{d("US")}, the place of the address {d("203.0.113.45")}, seen from here', "address"],
    ]
    return [[d(r[0]), r[1], r[2], r[3], r[4]] for r in rows]


CHECK_COLS = [C("Check", "key"), C("Status", "state", r=True), C("At", "time", k="at"), C("Detail", "words", k="detail"), C("Level", "words", k="level")]


def latest_checks(late=False):
    return W.block("checks", "Latest checks",
                   W.table(CHECK_COLS, checks_rows(late), form="list", size="mid", dense=True)
                   + W.more(a(f"{BASE}?view=checks", "Every check, 30 days")),
                   aside=f"pace: every {q(30, 'min')}", span=7,
                   source=W.src(["bb.relay_check_latest"], json=f"{JSON}/-/checks?limit=50",
                                sql="SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = 'wss://relay.damus.io'\nORDER BY type;"))


def nip11_block():
    lim = W.facts([
        ("declared NIPs", d("11 42 45 50 77")),
        ("tested NIPs", f'{d("11 42 77")} <span class="note">what this installation saw work</span>'),
        ("<code>max_limit</code>", d(500)),
        ("<code>max_message_length</code>", d("131,072")),
        ("<code>auth_required</code>", d("false")),
        ("<code>payment_required</code>", d("false")),
        ("<code>restricted_writes</code>", d("false")),
        ("<code>retention</code>", f'kinds {d(1)} and {d(7)}: {q(90, "d")}; every other kind: {q(365, "d")}'
                                   '<span class="note">as the relay states it: a policy, not a measurement</span>'),
    ])
    return W.block("nip11", "NIP-11 document", lim + W.more(a(f"{BASE}?view=docs", "The document as text, and its versions")),
                   aside=f"fetched {W.at('2026-12-09 10:33:03Z')}", span=5,
                   source=W.src(["bb.relay_check_latest"], json=JSON))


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
            C("Not classifiable", "num"), C("Unexplained", "num"), C("Back", "num"), C("Ids audited", "num"), C("Unexplained share", "val")]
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
    rows = [[d(m), W.pct(a_, 0), W.pct(b, 0), W.pct(c, 0), W.pct(e, 0), W.big(cp)] for m, a_, b, c, e, cp in DELAY]
    cols = [C("Month", "key"), C("First, under 1 ms", "num", k="first"), C("Under 1 s", "num", k="under 1 s"),
            C("1 s to 1 min", "num", k="1 s to 1 min"), C("1 min or more", "num", k="1 min or more"), C("Copies", "num")]
    return W.block("delay", "Arrival delay of copies",
                   W.say("How long after the first live copy anywhere this relay's first live copy arrived, for authors that "
                         "declare the relay as a write relay. Measured from this host: another host sees other delays.")
                   + W.table(cols, rows, form="list", size="mid", dense=True),
                   aside="measured from this host", span=6,
                   source=W.src(["bb.relay_lag"], json="/v1/stats/relays/wss/relay.damus.io?since=2026-09&until=2026-11",
                                sql="SELECT month, b, n\nFROM bb.relay_lag\nWHERE relay_url = 'wss://relay.damus.io' AND month >= '2026-09'\nORDER BY month, b;"))


def history_rows(url):
    out = []
    for (u, method), (windows, nxt) in COV.BANDS.items():
        if u != url:
            continue
        uid = "hist-" + u.split("://")[1].replace(".", "-") + "-" + method
        out.append([d(method), COV.band(windows, f"{u} {method}: history on created_at", uid), W.pct(COV.covered_share(windows, nxt), 0),
                    COV.failed_words(windows), COV.next_words(nxt)])
    return out


HIST_COLS = [C("Method", "key"), C(COV.axis_head(), "val", k="", cls="bandc br"), C("Covered", "num", k="covered", r=True),
             C("Not covered", "words", k="not covered"), C("Next window", "words", k="next window")]


def history_block(url=S.RELAY, extra=""):
    return W.block("history", "History coverage",
                   COV.key() + extra + W.table(HIST_COLS, history_rows(url), form="list", size="mid", dense=True)
                   + W.cap("A gap was never asked: unknown, not zero. A sighting count of 0 in a gap means “not asked”, "
                           "not “absent”."),
                   aside=f"on <code>created_at</code>, {d('2020')} to now", span=6,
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
SESSIONS7 = {"open": (1, 0, 0), "ok": (6, 41, 336), "interrupted": (1, 2, 0), "saturated": (0, 1, 0), "refused": (0, 0, 0),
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
            + W.grid(health_block(), latest_checks(), nip11_block(), seen_block(), soh_block(), removals_block(), history_block(),
                     delay_block(), sessions_block()))
    return W.Page("relay.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="a token holder, a healthy collected relay")


# ---------------------------------------------------------------- sub-views
def checks_view():
    items = [("open", 1748, "ok", None, None, 91, "10:38:12Z"), ("read", 1748, "ok", None, None, 131, "10:38:12Z"),
             ("open", 1747, "ok", None, None, 86, "10:08:09Z"), ("read", 1747, "ok", None, None, 128, "10:08:09Z"),
             ("open", 1746, "unknown", "monitor", "the canary failed on this round: the census side", None, "09:38:10Z"),
             ("read", 1746, "skip", "dependency", None, None, "09:38:10Z"),
             ("open", 1745, "ok", None, None, 90, "09:08:11Z"), ("read", 1745, "ok", None, None, 136, "09:08:11Z"),
             ("nip11", 1745, "ok", None, None, 212, "09:08:11Z"),
             ("open", 1744, "fail", "http", "HTTP 503 without Retry-After, while 2 sockets of this installation were open to the host", None, "08:38:09Z"),
             ("dns", 1743, "ok", None, None, 18, "08:20:41Z"), ("ssl", 1743, "ok", None, None, 74, "08:20:41Z")]
    rows = []
    for typ, rnd, st, reason, text, ms, at in items:
        rows.append([d(typ), W.lens("check_status", st), d(rnd), d(reason) if reason else "",
                     q(ms, "ms") if ms else "", W.at(f"2026-12-09 {at}"), W.esc(text) if text else ""])
    cols = [C("Check", "key"), C("Status", "state", r=True), C("Round", "val"), C("Reason", "val"), C("Duration", "num", k="duration"),
            C("At", "time", k="at"), C("Reason text", "words", k="text")]
    body = (header(S.RELAY, damus_facts()[:3], f"{JSON}/-/checks")
            + tabs("checks")
            + W.filters([("check", [("all", f"{BASE}?view=checks", True, None)] + [(t, f"{BASE}?view=checks&type={t}", False, None) for t in
                                    ("open", "read", "write", "nip11", "http", "dns", "ssl", "net", "geo", "live")]),
                         ("since", [("24 h", f"{BASE}?view=checks&since=1796726537", True, None), ("7 d", f"{BASE}?view=checks&since=1796208137", False, None),
                                    ("30 d", f"{BASE}?view=checks&since=1794220937", False, None)])])
            + W.block("list", "Checks, newest first",
                      W.table(cols, rows, form="list", size="wide", dense=True)
                      + W.cap("The round 1744 <code>open</code> failed with HTTP 503 while two sockets of this installation "
                              "were open to the host: the round counts as <b>limited</b>, not failed, and the health stays.")
                      + W.pager(f"1–{len(items)}{SEP}newest first", f"{BASE}?view=checks&since=1796726537&cursor=eyJrIjpbMTc5NjgwNTg4OTAwMF19"),
                      aside="census rows, from this installation",
                      source=W.src([], json=f"{JSON}/-/checks?since=1796726537", pg=True)))
    return W.Page("relay-checks.html", f"{BASE}?view=checks", "Checks of relay.damus.io", body, place="Relays", json=f"{JSON}/-/checks",
                  cli="bigbrotr relay show wss://relay.damus.io --checks --since 24h", state="sub-view: checks")


def sessions_view():
    items = [
        (4118022, "live", "anon", None, None, "2026-12-09 04:20:00Z", None, 168_204, 0, "open"),
        (4121380, "neg", "anon", "2026-12-08", "2026-12-09", "2026-12-09 10:01:02Z", "2026-12-09 10:01:09Z", 2_104, 0, "ok"),
        (4120117, "neg", "anon", "2026-12-07", "2026-12-08", "2026-12-09 09:01:00Z", "2026-12-09 09:01:06Z", 1_890, 0, "ok"),
        (4118020, "live", "anon", None, None, "2026-12-08 04:19:58Z", "2026-12-09 04:20:00Z", 544_918, 0, "ok"),
        (4116551, "neg", "anon", "2026-11-01", "2026-12-01", "2026-12-09 02:14:20Z", "2026-12-09 02:16:51Z", 1_220_400, 2, "inconsistent"),
        (4109003, "req", "anon", "2021-03-01", "2021-04-01", "2026-12-08 22:40:12Z", "2026-12-08 22:47:30Z", 41_208, 0, "ok"),
        (4102761, "req", "anon", "2021-02-01", "2021-03-01", "2026-12-08 20:02:41Z", "2026-12-08 20:03:30Z", 8_114, 0, "interrupted"),
    ]
    items.sort(key=lambda it: it[5], reverse=True)          # newest first, by start
    rows = []
    for sid, meth, acc, tf, tt, st, en, found, miss, status in items:
        win = f'{W.day(tf)} to {W.day(tt)}' if tf else '<span class="muted">arrival time, not created_at</span>'
        ran = f'{W.at(st)}' + (f' to {W.at(en)}' if en else " to now")
        rows.append([d(sid), W.lens("session_status", status), d(meth), d(acc), win, ran, n(found), n(miss)])
    cols = [C("Session", "key"), C("Status", "state", r=True), C("Method", "val"), C("Access", "val"), C("Window", "words", k="window"),
            C("Ran", "words", k="ran"), C("Found", "num"), C("Missing", "num")]
    body = (header(S.RELAY, damus_facts()[:4], f"{JSON}/-/sessions")
            + tabs("sessions")
            + W.filters([("method", [("all", f"{BASE}?view=sessions", True, None)] + [(m, f"{BASE}?view=sessions&method={m}", False, None) for m in ("live", "req", "neg")]),
                         ("status", [("all", f"{BASE}?view=sessions", True, None)] + [(s, f"{BASE}?view=sessions&status={s}", False, None) for s in MEANING])])
            + W.block("list", "Sessions, newest first",
                      W.table(cols, rows, form="list", size="wide", dense=True)
                      + W.cap("A <code>req</code> or <code>neg</code> window is a span of <code>created_at</code>; a live session "
                              "covers the time it read the socket. The <code>neg</code> session 4116551 ended <code>inconsistent</code>: "
                              "a spot check found an id it called absent, so it covers nothing and is asked again.")
                      + W.pager(f"1–{len(items)}{SEP}newest first", f"{BASE}?view=sessions&cursor=eyJrIjpbNDEwMjc2MV19"),
                      source=W.src(["bb.session"], json=f"{JSON}/-/sessions",
                                   sql="SELECT session, method, access, t_from, t_to, started, ended, found, missing, status\n"
                                       "FROM bb.session\nWHERE relay_url = 'wss://relay.damus.io'\nORDER BY started DESC\nLIMIT 50;")))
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
    versions = [("4f1c9a2e77d0…", "2026-11-30 06:12:40Z", "2026-12-09 10:33:03Z", "current"),
                ("a83be019c2f4…", "2026-06-02 11:40:09Z", "2026-11-30 05:42:38Z", ""),
                ("0d6e5b7119ab…", "2024-03-11 08:03:12Z", "2026-06-02 11:10:07Z", "")]
    rows = [[d(s), W.at(f), W.at(l), w] for s, f, l, w in versions]
    cols = [C("sha256", "key"), C("First fetched", "time", k="first fetched"), C("Last fetched", "time", k="last fetched"), C("Version", "words", k="version")]
    diff = [("supported_nips", "[11, 42, 45, 50]", "[11, 42, 45, 50, 77]"),
            ("version", '"1.0.2"', '"1.0.4"'),
            ("retention", "absent", '[{"kinds": [1, 7], "time": 7776000}, {"time": 31536000}]')]
    drows = [[f"<code>{k}</code>", f'<code class="any">{W.esc(o)}</code>', f'<code class="any">{W.esc(nw)}</code>'] for k, o, nw in diff]
    dcols = [C("Field", "key"), C("Before, a83be019…", "words", k="before"), C("Now, 4f1c9a2e…", "words", k="now")]
    body = (header(S.RELAY, damus_facts()[:3], f"{JSON}/-/docs")
            + tabs("docs")
            + W.grid(
                W.block("doc", "The current document",
                        W.say(f"As the relay serves it at <code>https://relay.damus.io</code> with "
                              "<code>Accept: application/nostr+json</code>, shown as escaped text. Declared, not measured.")
                        + f'<pre class="code"><code>{W.esc(DOC)}</code></pre>',
                        aside=f"fetched {W.at('2026-12-09 10:33:03Z')}", span=7,
                        source=W.src([], json=f"{JSON}/-/docs/4f1c9a2e77d0", pg=True)),
                W.block("diff", f"What changed on {W.day('2026-11-30')}",
                        W.table(dcols, drows, form="list", size="", dense=True)
                        + W.cap("Fields the relay changed between the two versions; volatile fields left out."),
                        span=5),
                W.block("versions", "Versions",
                        W.table(cols, rows, form="list", size="", dense=True),
                        span=12, source=W.src([], json=f"{JSON}/-/docs", pg=True))))
    return W.Page("relay-docs.html", f"{BASE}?view=docs", "NIP-11 documents of relay.damus.io", body, place="Relays",
                  json=f"{JSON}/-/docs", state="sub-view: NIP-11 documents")


# ---------------------------------------------------------------- states
BG = "wss://relay.nostr.bg"
BG_PATH = W.relay_path(BG)
BG_JSON = "/v1/relays/wss/relay.nostr.bg"
RB, OB, RDB = _health(9, refused_from=datetime(2026, 11, 24, tzinfo=UTC), open_ms=214, read_ms=260)
CHARTS["relay-health-bg"] = {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-bg", "asof": S.AS_OF,
                             "data": {"days": DAYS, "rounds": RB, "open": OB, "read": RDB, "relay": "relay.nostr.bg",
                                      "stopped": "census stopped: unknown", "gap_words": "every attempt refused: no time",
                                      "below": "UTC days, 2026 · from 11-24 every attempt refused; the host paused between them",
                                      "caption": "Census rounds of relay.nostr.bg per day, as shares of the rounds attempted. From 2026-11-24 the relay "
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
         f'reason {d("monitor")}: host paused until {W.at(NEXT_TRY)}', "relay"],
        ["read", W.lens("check_status", "skip"), W.at("2026-12-09 10:38:12Z"), f'reason {d("monitor")}: host paused', "relay"],
        ["open", W.lens("check_status", "fail"), W.at("2026-12-09 05:12:10Z"),
         f'the last attempt{SEP}reason {d("http")}, HTTP {d(429)}, no Retry-After{SEP}server {d("nginx")}', "relay"],
        ["nip11", W.lens("check_status", "ok"), W.at("2026-11-23 18:02:11Z"), f'strfry {d("0.9.6")}{SEP}fetched before the refusals', "relay"],
        ["dns", W.lens("check_status", "ok"), W.at("2026-12-09 08:20:41Z"), f'A {d("198.51.100.23")}{SEP}AAAA none',
         '<span class="muted">shared by the host</span>'],
    ]
    return W.block("checks", "Latest checks",
                   W.table(CHECK_COLS, [[d(r[0])] + r[1:] for r in rows], form="list", size="mid", dense=True)
                   + W.cap("During the pause the census writes <code>skip</code> with reason <code>monitor</code> and "
                           "opens no connection to the host."),
                   aside="the host is paused", span=7,
                   source=W.src(["bb.relay_check_latest"], json=f"{BG_JSON}/-/checks?limit=50",
                                sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{BG}'\nORDER BY type;"))


def bg_nip11():
    lim = W.facts([("declared NIPs", d("11 77")), ("tested NIPs", d("11 77")), ("<code>max_limit</code>", d(500)),
                   ("<code>auth_required</code>", d("false")), ("<code>retention</code>", '<span class="muted">not declared</span>')])
    return W.block("nip11", "NIP-11 document", lim, aside=f"fetched {W.at('2026-11-23 18:02:11Z')}", span=5,
                   source=W.src(["bb.relay_check_latest"], json=BG_JSON))


def bg_removals():
    unx, aud = BG_ROW["removals"]
    rows = [[d(S.MONTH), n(0), n(214), n(18), n(0), n(0), n(unx), n(0), W.big(aud),
             f'<span title="{unx:,} of {aud:,} ids audited">{small_pct(unx / aud)}</span>']]
    cols = [C("Month", "key"), C("Retention", "num"), C("Superseded", "num"), C("Deleted", "num"), C("Expired", "num"),
            C("Not classifiable", "num"), C("Unexplained", "num"), C("Back", "num"), C("Ids audited", "num"), C("Unexplained share", "val")]
    return W.block("removals", "Removals",
                   W.table(cols, rows, form="compare", dense=True)
                   + W.cap(f"The audit of {d(S.MONTH)} ran on the windows read before the refusals."),
                   aside="after an audit", span=12,
                   source=W.src(["bb.relay_removal_month"], json=f"/v1/stats/relays/wss/relay.nostr.bg?since={S.MONTH}&until={S.MONTH}",
                                sql=f"SELECT *\nFROM bb.relay_removal_month\nWHERE relay_url = '{BG}' AND month = 202611;"))


def refused():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             W.unknown(f'refuses this installation since {W.day("2026-11-24")}{SEP}next try at {W.at(NEXT_TRY)}'),
             "clearnet", "collected: <code>history</code>, method <code>req</code>",
             f'known since {W.day("2023-02-14")}, discovered in a relay list']
    words = [f"Every new connection gets HTTP 429. A refusal never changes the health: the census does not judge a relay "
             f"that refuses it. If every round stays refused until {W.day('2026-12-24')}, the relay becomes "
             "<code>dormant</code>."]
    back = W.notice("note", "Events before 2023-07: unknown, not zero",
                    f"No history session has covered 2020-01 to 2023-06 on this relay yet (queued, position {d(212)} of {n(COV.QUEUE)}). "
                    "0 sightings in that range means “not asked”, not “absent”.")
    soh_events, share, (yes, no, unk) = BG_ROW["soh"]
    unx, aud = BG_ROW["removals"]
    census = W.figs([
        ("Open, median of 24 h", W.unknown("no ok open check"), f"the {n(4)} attempts of 24 h were refused"),
        ("Open success, 7 days", f'{n(0)} <span class="unit">of</span> {n(26)}',
         f"rounds attempted; {n(26)} refused are left out; the other rounds skipped while the host was paused"),
        ("Live session", W.unknown("none"), "collect waits for the pause of the host"),
        ("Last refused answer", d("429"), f'no Retry-After{SEP}server {d("nginx")}'),
    ], "From the census and collect")
    record = W.figs([
        ("Seen in 30 days", W.big(BG_ROW["events_30d"]), f"by this installation, all before {W.day('2026-11-24')}"),
        (f"Seen only here, {d(S.MONTH)}",
         f'<span title="{soh_events:,} events: author declares the relay {yes:,} · does not {no:,} · unknown {unk:,}">{W.pct(share)}</span>',
         f'{n(soh_events)} events{SEP}of {n(S.RELAYS_COVERED)} covering'),
        (f"Unexplained, {d(S.MONTH)}", small_pct(unx / aud), f'{n(unx)} copies of {W.big(aud)} ids audited'),
        ("History covered", W.pct(COV.history_of(BG)[1], 0),
         f'<code>req</code> from {W.day(COV.history_of(BG)[0])}{SEP}last session {W.lens("session_status", "refused")}'),
    ], "From the record")
    body = (header(BG, facts, BG_JSON, words)
            + tabs("summary", BG_PATH)
            + W.block("numbers", "In numbers", census + record, aside=f"as of {d('10:42Z')}",
                      source=W.src(["bb.relay_check_latest", "bb.relay_day", "bb.seen_only_here", "bb.relay_removal_month"], json=BG_JSON))
            + W.grid(health_block("relay-health-bg"), bg_checks(), bg_nip11(), bg_removals(),
                     history_block(BG, extra=back)))
    return W.Page("relay-refused.html", BG_PATH, "Relay relay.nostr.bg", body, place="Relays", json=BG_JSON,
                  cli=f"bigbrotr relay show {BG}", state="a relay that refuses this installation")


DORMANT = "wss://relay.nostrich.de"
DORMANT_PATH = W.relay_path(DORMANT)
DORMANT_JSON = "/v1/relays/wss/relay.nostrich.de"


def dormant():
    facts = [f'state {W.lens("relay_state", "dormant")} (down since {W.day("2026-11-05")})',
             '<span class="muted">no health word: health is judged only for an active relay</span>',
             "clearnet", "not collected while dormant: collect contacts only active relays",
             f'known since {W.day("2023-04-02")}, discovered in a relay list']
    rows = [["open", W.lens("check_status", "fail"), W.at("2026-12-09 06:00:14Z"), f'reason {d("dns")}: no A or AAAA record', "relay"],
            ["open", W.lens("check_status", "fail"), W.at("2026-12-08 06:00:11Z"), f'reason {d("dns")}: no A or AAAA record', "relay"],
            ["open", W.lens("check_status", "fail"), W.at("2026-12-07 06:00:09Z"), f'reason {d("dns")}: no A or AAAA record', "relay"]]
    nums = W.figs([
        ("Last answered round", W.day("2026-11-05"), f"at {d('13:30:02Z')}; {d('dormant')} 7 days later, {W.day('2026-11-12')}"),
        ("Re-check", f'{n(1)} <span class="unit">a day</span>', f"the next at {W.at('2026-12-10 06:00:00Z')}; one answered round makes it active"),
        ("Events seen", W.big(4_120_337), f"by this installation, until {W.day('2026-11-05')}"),
    ], "From the census and the record")
    body = (header(DORMANT, facts, DORMANT_JSON)
            + tabs("summary", DORMANT_PATH)
            + W.block("numbers", "In numbers", nums, aside=f"as of {d('10:42Z')}", source=W.src(["bb.relay"], json=DORMANT_JSON))
            + W.grid(W.block("checks", "Re-checks, newest first", W.table(CHECK_COLS, [[d(r[0])] + r[1:] for r in rows], form="list",
                                                                            size="mid", dense=True),
                             aside="once a day", span=12,
                             source=W.src([], json=f"{DORMANT_JSON}/-/checks?since={1796812937 - 7 * 86400}",
                                          pg=True))))
    return W.Page("relay-dormant.html", DORMANT_PATH, "Relay relay.nostrich.de", body, place="Relays", json=DORMANT_JSON,
                  cli=f"bigbrotr relay show {DORMANT}", state="a dormant relay: down for 7 days")


def stale():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             W.unknown(f'health unknown{SEP}last round at {W.at("2026-12-09 08:51:40Z")}'),
             "clearnet", f'collected: <code>live</code> and <code>history</code>, method <code>neg</code>',
             f'known since {W.day("2024-03-11")}, discovered in an event']
    note = W.notice("warn", "The census is behind: health unknown",
                    f"The last census round ended {q(1, 'h')} {q(51, 'min')} ago, more than 3 round intervals ({q(1, 'h')} {q(30, 'min')}). "
                    "A health word that old is not shown as current: it reads <code>unknown</code> until a new round ends. "
                    "The live socket of collect still delivers.",
                    ways=["bigbrotr census status", "docker compose ps census"])
    nums = W.figs([
        ("Open, median of 24 h", q(88, "ms"), f'last measured {d("08:51Z")}'),
        ("Open success, 7 days", f'{n(318)} <span class="unit">of</span> {n(323)}', f'rounds attempted; {n(2)} limited, {n(3)} unknown are left out'),
        ("Live session", d("4118022"), f'since {d("04:20Z")}{SEP}sockets: live {d(1)}, history {d(1)}'),
        ("Copies, 24 h", n(544_918), f'since the start {W.big(171_733_207)}'),
    ], "From the census and collect")
    body = (header(S.RELAY, facts, JSON)
            + tabs("summary") + note
            + W.block("numbers", "In numbers", nums, aside=f"as of {d('10:42Z')}", source=W.src(["bb.relay_check_latest"], json=JSON))
            + W.grid(latest_checks(late=True)))
    return W.Page("relay-stale.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="the census is behind: health unknown")


KNOWN = "ws://mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion"
KNOWN_PATH = W.relay_path(KNOWN)
KNOWN_JSON = "/v1/relays/ws/mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion"
RK, OK_, RDK = _health(13, open_ms=2610, read_ms=880)
CHARTS["relay-health-known"] = {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-known", "asof": S.AS_OF,
                                "data": {"days": DAYS, "rounds": RK, "open": OK_, "read": RDK, "relay": "mlzqqphw…te63hyzr.onion",
                                         "stopped": "census stopped: unknown", "below": NOTE_BELOW,
                                         "caption": "Census rounds of the relay per day, through Tor, from this installation."}}
API["relay-health-known"] = (f"{KNOWN_JSON}/-/checks?since=1794268800",
                              "SELECT day, rounds, answered, open_ms_p50, read_ms_p50\nFROM bb.relay_health_day\n"
                              f"WHERE relay_url = '{KNOWN}' AND day >= today() - 30\nORDER BY day;")


def not_collected():
    facts = [f'state {W.lens("relay_state", "active")} <span class="muted">(validated)</span>',
             f'health {W.lens("relay_health", "up")} <span class="muted">from this installation</span>',
             "tor", "<b>not collected</b>: known and validated, this installation does not collect from it",
             f'known since {W.day("2026-08-19")}, discovered in a relay list']
    nums = W.figs([
        ("Open, median of 24 h", q("2.6", "s"), f'read {q(880, "ms")}{SEP}through a Tor circuit'),
        ("Open success, 7 days", f'{n(329)} <span class="unit">of</span> {n(336)}', f'rounds attempted; {n(7)} unknown are left out'),
        ("Live session", W.unknown("not collected"), ""),
        ("Copies", W.unknown("not collected"), ""),
    ], "From the census")
    gone = W.notice("note", "Events seen, removals, history: not collected",
                    "This installation knows this relay and does not collect from it, so it has no sightings, sessions or "
                    "audits here. That is “not collected”, not “empty”.")
    body = (header(KNOWN, facts, KNOWN_JSON)
            + tabs("summary", KNOWN_PATH)
            + W.block("numbers", "In numbers", nums, aside=f"as of {d('10:42Z')}", source=W.src(["bb.relay_check_latest"], json=KNOWN_JSON))
            + W.grid(health_block("relay-health-known"))
            + gone)
    return W.Page("relay-not-collected.html", KNOWN_PATH, "Relay mlzqqphw…te63hyzr.onion", body, place="Relays", json=KNOWN_JSON,
                  cli=f"bigbrotr relay show {KNOWN}", state="a known relay, not collected")


def alias():
    url = "wss://relay.damus.io/nostr"
    body = (W.title("Relay", ent=W.esc(url), json="/v1/relays/wss/relay.damus.io/nostr")
            + W.lede(f'Alias of {W.relay(S.RELAY)}, tested on {W.day("2026-11-19")}.'))
    return W.Page("relay-alias.html", "/relays/wss/relay.damus.io/nostr", "Relay relay.damus.io/nostr", body, place="Relays",
                  json="/v1/relays/wss/relay.damus.io/nostr", cli=f"bigbrotr relay show {url}", state="an alias address")


def pages():
    return [summary(), checks_view(), sessions_view(), docs_view(), refused(), stale(), not_collected(), dormant(), alias()]
