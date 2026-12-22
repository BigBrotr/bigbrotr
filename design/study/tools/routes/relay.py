"""The relay page (`/relays/{scheme}/{host}[/path]`), one page for two readers (web.md#relay). A person who chooses a
relay asks: does it answer, how fast from here, does it take writes, does it keep events, who writes there. The
operator of the relay asks: how does this installation see my relay, what does it ask of it, how do I limit or block
it. The page answers first (one line of facts, one line of answer, four figures), then gives the detail in tabs by
`?view=`: Summary, Checks, Collection, Sessions, Documents.

The headline for "is it reachable" is the reachable share of relay reach, with the hours it rests on. Before reach
has data the answer line starts with the health word and the first figure is the open success of 7 days:
relay-before-reach.html draws that form.

Files: relay.html, relay-checks.html, relay-collection.html, relay-sessions.html, relay-docs.html; the states
relay-before-reach.html, relay-refused.html (a relay that refuses this installation), relay-stale.html (the census is
behind: health unknown),
relay-not-collected.html (a known relay outside the `[collect] relays` list: not collected, not measured),
relay-dormant.html (down for 7 days), relay-monitor-only.html (the census only: nothing collected), relay-alias.html
(an alias: a registry URL counted under another relay).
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
# health_days of the relay document: the last 30 closed UTC days, 11-09 … 12-08 (api.md#res-relay)
DAYS = [datetime(2026, 11, 9, tzinfo=UTC) + timedelta(days=i) for i in range(30)]
STOPPED = "11-21"                            # the census did not run that day (host maintenance): no round, absent
# where the census measures from (latency.vantage, census.md#reading): families, 2-character geohash, AS number
VANTAGE = f"AS {d(24940)}, area {d('u0')}, IPv4 and IPv6"      # the place a network time was measured from: once, in the Reach group


def _health(seed, refused_from=None, ok_scale=1.0, open_ms=88, read_ms=131, per_day=288, fail_day=None):
    """Rounds per day by outcome (answered, limited, failed, refused, unknown add up to rounds), and the daily medians
    of open and read. A relay whose collect socket delivers has a round every 5 min, 288 a day; a relay that only the
    census reads has one every 30 min, 48 a day (census.md#health-evidence)."""
    rnd = random.Random(seed)
    rounds, opens, reads = [], [], []
    for i, day in enumerate(DAYS):
        if f"{day:%m-%d}" == STOPPED:
            rounds.append(None)
            opens.append(None)
            reads.append(None)
            continue
        total = per_day
        r = {"answered": total, "limited": 0, "refused": 0, "failed": 0, "unknown": 0}
        if refused_from and day >= refused_from:
            # the census tries the host only when its pause ends (60 s doubling to 6 h): the other rounds are skip
            tries = 12 if day == refused_from else 4                 # then 6 h pauses: 4 tries a day
            r = {"answered": 0, "limited": 0, "refused": tries, "failed": 0, "unknown": 0}
        else:
            if f"{day:%m-%d}" == fail_day:          # no answer on the socket or a fresh connection for 45 min: down after
                r["failed"], r["answered"] = 9, total - 9      # the third failed round, up again at the next answered one
            if f"{day:%m-%d}" == "12-08" and per_day == 288:      # the item of api.md#res-relay: new connections refused
                r["limited"], r["unknown"], r["answered"] = 2, 3, total - 5   # while the socket delivers; canary failures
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


R, O, RD = _health(3, fail_day="11-27")
CAP = (f"Rounds of relay.damus.io per day, the last 30 closed UTC days, 2026-11-09 to 2026-12-08. "
       "The live socket of collect delivers, so a round judges the relay every 5 min: 288 a day, the five outcomes add up "
       "to them. On 2026-11-21 the census did not run (host maintenance): no round, unknown. A limited round (new "
       "connections fail while a socket of this installation gets answers), a refused round and an unknown round leave "
       "the health as it was.")
NOTE_BELOW = "UTC days, 2026, the last 30 closed · 11-21: census stopped: unknown"
CHARTS = {
    "relay-health-damus": {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-damus", "asof": S.AS_OF,
                           "data": {"days": DAYS, "rounds": R, "open": O, "read": RD, "relay": "relay.damus.io",
                                    "stopped": "census stopped: unknown", "below": NOTE_BELOW, "caption": CAP}},
}


def health_api(url, json):
    """The field health_days of the relay document, and its SQL: the nine columns of bb.relay_health_day."""
    return (json, "SELECT day, rounds, answered, limited, failed, refused, unknown, open_p50_ms, read_p50_ms\n"
                  f"FROM bb.relay_health_day\nWHERE relay_url = '{url}' AND day >= today() - 30 AND day < today()\nORDER BY day;")


API = {"relay-health-damus": health_api(S.RELAY, JSON)}   # the JSON and SQL of the charts of this module (chart_data reads it)


SEEN_X = DAYS                                            # the 30 closed days 11-09 … 12-08, as on the home


def _days(seed, mean):
    rnd = random.Random(seed)
    return [int(mean + rnd.gauss(0, mean * 0.06) + (mean * 0.08 if dd.weekday() >= 5 else 0)) for dd in SEEN_X]


def _to_total(values, total):
    """Scale the days so that they add up to the total of the relay row (seen 30 d), to the event."""
    s = sum(values)
    out = [round(v * total / s) for v in values]
    out[-1] += total - sum(out)
    return out


# monitor only: no collect socket, so a round every 30 min, 48 a day, and none is limited (census.md#health-evidence)
R_CENSUS = _health(3, fail_day="11-27", per_day=48)[0]
for _r in R_CENSUS:
    if _r and _r["failed"]:
        _r["failed"], _r["answered"] = 2, _r["answered"] + 7      # 45 min with no answer: 2 failed rounds of 30 min
CHARTS["relay-health-damus-census"] = {**CHARTS["relay-health-damus"], "api": "relay-health-damus-census",
                                       "data": {**CHARTS["relay-health-damus"]["data"], "rounds": R_CENSUS,
                                                "caption": CAP.replace("The live socket of collect delivers, so a round judges "
                                                                       "the relay every 5 min: 288 a day", "Only the census "
                                                                       "reads the relay, so a round judges it every 30 min: "
                                                                       "48 a day").replace(
                                                    "A limited round (new connections fail while a socket of "
                                                    "this installation gets answers), a refused round", "A refused round")}}
API["relay-health-damus-census"] = API["relay-health-damus"]


SEEN_DAYS = _to_total(_days(5, DAMUS["events_30d"] / 30), DAMUS["events_30d"])
CHARTS["relay-days-damus"] = {"form": "columns", "src": ["bb.relay_day"], "api": "relay-days-damus", "asof": S.AS_OF,
                              "data": {"days": SEEN_X, "values": SEEN_DAYS, "what": "Events seen on relay.damus.io per created_at day",
                                       "above": "events (M)", "below": "`created_at` day (UTC), 2026",
                                       "tip": "events", "col_day": "Day", "col_value": "Events", "height": 96}}
API["relay-days-damus"] = (JSON,
                            "SELECT day, events\nFROM bb.relay_day\nWHERE relay_url = 'wss://relay.damus.io' AND day >= today() - 30\nORDER BY day;")


# ---------------------------------------------------------------- parts
def tabs(current, base=BASE):
    """The sub-views of one relay, each a URL: the Summary reads two documents, the others one each."""
    return W.tabs([("Summary", base, current == "summary", None), ("Checks", f"{base}?view=checks", current == "checks", None),
                   ("Collection", f"{base}?view=collection", current == "collection", None),
                   ("Sessions", f"{base}?view=sessions", current == "sessions", None),
                   ("Documents", f"{base}?view=docs", current == "docs", None)])


def share_title(url, tab=None):
    """The title of a relay page (web.md#share): the host first, then "relay", the tab, the name of the installation."""
    return SEP.join([url.partition("://")[2], "relay"] + ([tab] if tab else []) + [S.IDENTITY_NAME])


def header(url, facts, json, words=None, answer=None, notes=""):
    """The head of a relay page: where it is, the title, one line of short facts, the notice of a state, one line
    of answer."""
    out = W.crumb([("Relays", "/relays"), ("List", "/relays")]) + W.title("Relay", ent=W.esc(url), json=json, sub=facts) + notes
    if answer or words:
        # the answer is one line of facts, each whole; the words under it are a sentence, which keeps the measure
        parts = answer.split(SEP) if isinstance(answer, str) else (answer or [])
        out += ('<section class="answer" aria-label="The answer in short">' + (W.inline(parts, "answer-l") if parts else "")
                + "".join(f'<p class="say">{w}</p>' for w in words or []) + "</section>")
    return out


def reach_of(url):
    """(reachable share, measured hours, unknown hours, refused hours) of the last 30 closed days (bb.relay_reach)."""
    _, reach, unreach, unk, refused, *_ = next(r for r in S.REACH + S.REACH_TOR if r[0] == url)
    return reach / (reach + unreach), reach + unreach, unk, refused


def hours(v):
    return q(f"{v:g}", "h")


def damus_facts(health=None):
    return [W.lens("relay_state", "active"), health or W.lens("relay_health", "up"), d("clearnet"),
            "collected: <code>live</code> and <code>history</code>", f'known since {W.day("2024-03-11")}',
            f'aliases {a("/relays/wss/relay.damus.io/nostr", d("/nostr"))} and {d("/inbox")}']


DECLARED_BY = S.DIRECTORY[S.RELAY]["declared_by"]     # authors whose stored relay list names the relay as a write relay
KEEPS_D = S.DIRECTORY[S.RELAY]["keeps"][0]            # the oldest event the relay returned, in days: measured
SUCCESS7 = (331, 336, 2, 0, 3)                        # open_success of 7 days: ok, attempted; limited, refused, unknown left out


def success_words(ok=SUCCESS7[0], attempted=SUCCESS7[1]):
    return f"{n(ok)} of {n(attempted)} open rounds answered in 7 days"


def damus_answer(open_words=None, reach=True, health=None):
    """The one line of answer: the reachable share with its hours, the open median, the access, the events seen in
    30 days, the authors that declare it. Before reach has data it starts with the health word and the open success
    of 7 days. A part whose field has no data is left out."""
    share, measured, _, _ = reach_of(S.RELAY)
    first = (f"Reachable {W.pct(share)} of {hours(measured)} in 30 days" if reach else
             f"{health or W.lens('relay_health', 'up')}: {success_words()}")
    return (first + SEP + (open_words or f"open {q(88, 'ms')} (median, 24 h)") + f"{SEP}open to read and write{SEP}"
            f"{n(DAMUS['events_30d'])} events seen in 30 days{SEP}declared by {n(DECLARED_BY)} authors")


def reach_fig(url):
    share, measured, unk, refused = reach_of(url)
    return ("Reachable, 30 d", a("/stats/relay-reach", W.pct(share)),
            f"of {hours(measured)} measured" + (f"{SEP}{hours(refused)} refused" if refused else "") + f"{SEP}{hours(unk)} unknown")


def success_fig(ok=SUCCESS7[0], attempted=SUCCESS7[1], limited=SUCCESS7[2], refused=SUCCESS7[3], unknown=SUCCESS7[4]):
    """The first figure before reach has data: the open success of 7 days, with its counts."""
    left = SEP.join(f"{n(v)} {w}" for v, w in ((limited, "limited"), (refused, "refused"), (unknown, "unknown")) if v)
    return ("Open success, 7 days", f'{n(ok)} <span class="unit">of</span> {n(attempted)}',
            "rounds attempted" + (f"{SEP}left out: {left}" if left else ""))


def keeps_fig():
    return ("Keeps", q(KEEPS_D, "d"), f"measured{SEP}declares {q(90, 'd')} for kinds {d(1)} and {d(7)}")


def figures(open_sub=None, reach=True, success=None):
    """The four figures of a collected relay: is it reachable, how fast from here, what it gave, what it keeps."""
    return W.provisional("q-119") + W.figs([
        reach_fig(S.RELAY) if reach else (success or success_fig()),
        ("Open, median 24 h", q(88, "ms"), open_sub or f"read {q(131, 'ms')}"),
        ("Events seen, 30 d", a(f"/events?relay={S.RELAY}&since=2026-11-09", W.big(DAMUS["events_30d"])), f"complete to {W.day(S.COMPLETE_TO)}"),
        keeps_fig(),
    ], "The relay in four numbers")


WRITES = "writes accepted, stored and kept: the write probe read its event back after 24 h"


def factsheet(census_only=False, reach=True, success=None):
    """The fact sheet of relay.damus.io, in six groups. census_only: this installation runs only the census, so the
    groups of the record say "not collected". reach: the reachable share and the place among the relays of the
    network stand first (v0.10); before it, the open success of 7 days."""
    share, measured, unk, _ = reach_of(S.RELAY)
    soh_events, soh_share, _ = DAMUS["soh"]
    unexpl, audited = DAMUS["removals"]
    nc = W.unknown(W.MONITOR)
    reach_rows = ([f"reachable {W.pct(share)} of {hours(measured)} measured{SEP}{hours(unk)} unknown",
                   f"more reachable than {W.pct(0.71, 0)} of {n(1_371)} clearnet relays"] if reach else
                  [success or f"{success_words()}"])
    groups = [
        ("Reach", reach_rows + [f"open {q(88, 'ms')}{SEP}read {q(131, 'ms')} (medians, 24 h)",
                                f'measured from {VANTAGE} ({a("/about", "About")})']),
        ("Access", ["open: no AUTH and no payment, as declared and as the checks saw",
                    WRITES, f"<code>max_limit</code> {d(500)}"]),
        ("Keeps", [nc] if census_only else
                  [f"no event older than {q(KEEPS_D, 'd')} was returned (measured, kinds {d(1)} and {d(7)})",
                   f"declares {q(90, 'd')} for kinds {d(1)} and {d(7)}, {q(365, 'd')} for every other kind",
                   f"gone with no cause in the record: {small_pct(unexpl / audited)} of {n(audited)} ids"]),
        ("Holds", [nc] if census_only else
                  [f"{n(DAMUS['events_30d'])} events seen in 30 days",
                   f"on no other relay: {W.pct(soh_share)} of its events of {d(S.MONTH)}",
                   f"first to deliver {W.pct(0.121)} of new events"]),
        ("Who writes there", [nc] if census_only else
                             [f"declared by {n(DECLARED_BY)} authors", f"{W.pct(0.62, 0)} of its events come from authors who declare it"]),
        ("Software", [f"strfry {d('1.0.4')}, as declared", f"declares NIPs {d('11 42 45 50 77')}",
                      f"tested here: {d('11 42' if census_only else '11 42 77')}", f"{d('US')}: the place of the address that answered"]),
    ]
    views = ["bb.relay", "bb.relay_check_latest"] + (["bb.relay_reach(30)"] if reach else []) + (
        [] if census_only else ["bb.retention_horizon", "bb.relay_declared", "bb.relay_first"])
    return W.provisional("q-117", "q-119", "q-121", "I7") + W.block("sheet", "Fact sheet", W.factsheet(groups), aside=f"as of {W.asof()}",
                   source=W.src(views, json=JSON,
                                sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{S.RELAY}';"))


# the User-Agent of every connection and request of collect and census (census.md#identity), with the contact set
USER_AGENT = f"bigbrotr/{W.VERSION_MARK} (+https://bigbrotr.com/operators; mailto:{S.CONTACT})"


def operator_block(url=S.RELAY, json=JSON, last24=None, first=None, span=12):
    """For the operator of this relay: how this installation names itself, what it did there in 24 h, where the
    rules are, and the contact of the operator of this installation. first: the refusal line, when one is in force."""
    last24 = last24 or (f"{n(1)} live socket{SEP}{n(0)} history sockets{SEP}{n(45)} checks{SEP}{n(RECEIVED24)} events received")
    rows = [
        f"This installation reads the relay as <code>{W.esc(USER_AGENT)}</code>",
        f"In the last 24 h: {last24}",
        f'What it asks, how often, and how to limit or block it: <a href="https://bigbrotr.com/operators">bigbrotr.com/operators</a>',
        f'Contact of this installation: <a href="mailto:{S.CONTACT}">{S.CONTACT}</a>']
    return W.block("operator", "For the operator of this relay", '<ul class="oplines">' + (f'<li class="first">{first}</li>' if first else "")
                   + "".join(f"<li>{r}</li>" for r in rows) + "</ul>",
                   span=span, source=W.src(["bb.session", "bb.relay_check_latest"], json=json,
                                           words="<code>[identity]</code> of <code>/v1/meta</code>",
                                           sql=f"SELECT method, status, count() AS sessions, sum(found) AS received\nFROM bb.session\n"
                                               f"WHERE relay_url = '{url}' AND started >= now() - INTERVAL 24 HOUR\nGROUP BY method, status;"))


LIMITED = ("<b>limited</b> 2 rounds in 24 h: new connections fail while the sockets of this installation get answers "
           "(HTTP 503 without Retry-After). The health stays as it was.")


def nip11_src(url, json):
    """The source line of a NIP-11 block: the document in bigbrotr.docs, through the day row that names it."""
    return W.src(["bigbrotr.docs", "bb.relay_health_day"], json=json,
                 sql=f"SELECT d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\n"
                     f"WHERE h.relay_url = '{url}'\nORDER BY h.day DESC\nLIMIT 1;")


def health_block(name="relay-health-damus", url=S.RELAY, success=None, span=12):
    """health_days of the relay document (relay_health_day): the rounds of each closed day by outcome, and the daily
    medians of open and read. The open success of 7 days is the detail of the reachable share."""
    success = success if success is not None else (
        f"Open success, 7 days: {n(331)} of {n(336)} rounds attempted; {n(2)} limited, {n(0)} refused, {n(3)} unknown are left out.")
    return W.block("health", "Health, 30 days", (W.say(success) if success else "") + W.chart(name),
                   aside=f"complete to {W.day(S.COMPLETE_TO)}", span=span)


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
        ["write", W.lens("check_status", "ok"), W.at("2026-12-09 06:08:14Z"), f'accepted: {d("OK true")}{SEP}{q(212, "ms")} from EVENT to OK', "relay"],
        ["stored", W.lens("check_status", "ok"), W.at("2026-12-09 06:08:15Z"), "read back by its id on a second connection", "relay"],
        ["retained", W.lens("check_status", "ok"), W.at("2026-12-09 06:08:13Z"),
         f'the probe event of the day before was returned{SEP}probe age {q(24, "h")}', "relay"],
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
                   ,
                   aside=f"pace: every {q(30, 'min')}", span=span,
                   source=W.src(["bb.relay_check_latest"], json=f"{JSON}/-/checks?limit=50",
                                sql="SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = 'wss://relay.damus.io'\nORDER BY type;"))


# the last NIP-11 fetch of the relay: every page that names it reads this one time
NIP11_AT = "2026-12-09 10:33:03Z"


def nip11_block(fetched=NIP11_AT, tested="11 42 77", span=5):
    lim = W.facts([
        ("declares NIPs", d("11 42 45 50 77")),
        ("tested here", f'{d(tested)} <span class="note">what this installation saw work</span>'),
        ("<code>max_limit</code>", d(500)),
        ("<code>max_message_length</code>", d("131,072")),
        ("<code>auth_required</code>", d("false")),
        ("<code>payment_required</code>", d("false")),
        ("<code>restricted_writes</code>", d("false")),
        ("<code>retention</code>", f'kinds {d(1)} and {d(7)}: {q(90, "d")}; every other kind: {q(365, "d")}',
         "as the relay states it: a policy, not a measurement", True),      # words in the text face, the values mono
    ])
    return W.block("nip11", "NIP-11 document", lim,
                   aside=f"fetched {W.at(fetched)}", span=span,
                   source=nip11_src(S.RELAY, JSON))


def seen_block(span=12):
    return W.block("seen", "Events seen, 30 days", W.chart("relay-days-damus"),
                   aside=f"complete to {W.day(S.COMPLETE_TO)}", span=span)


def soh_block(span=None):
    soh_events, share, (yes, no, unk) = DAMUS["soh"]
    return W.block("soh", f"On no other relay, {d(S.MONTH)}",
                   W.figs([("Share of the relay's events", W.pct(share), f"{n(soh_events)} events of the month")], "On no other relay")
                   + W.say(f"Among {n(S.RELAYS_COVERED)} relays that covered {d(S.MONTH)}. The author declares this relay as a "
                           f"write relay for {n(yes)}, does not for {n(no)}; for {n(unk)} no stored relay list tells. "
                           "An event on a relay that is not collected counts here."),
                   span=span,
                   source=W.src(["bb.seen_on_no_other", "bb.coverage_month"], json=f"/v1/stats/relays/wss/relay.damus.io?since={S.MONTH}&until={S.MONTH}",
                                sql="SELECT declared, events\nFROM bb.seen_on_no_other\n"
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
            C("Not classifiable", "num"), C("No cause in the record", "num"), C("Back", "num"), C("Ids audited", "num"), C("No cause, share", "num")]
    return W.block("removals", "Removals by cause",
                   W.say("Events that the relay did not return when an audit asked again, by cause. Retention, "
                         "a newer version, a deletion and expiry are causes that the NIPs allow. The relay declares a retention "
                         f"of {q(90, 'd')} for kinds {d(1)} and {d(7)}, and {q(365, 'd')} for the others; no event went for retention.")
                   + W.table(cols, rows, form="compare", dense=True)
                   + W.more('Each event that was not returned, with its session: the view <code>bb.transition</code> (SQL below); no page lists them.'),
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
            C("65.5 s or more", "num", k="65.5 s or more"), C("Events received", "num")]
    return W.block("delay", "Arrival delay",
                   W.say("How long after the first live arrival anywhere the event first arrived live from this relay, for "
                         "authors that declare the relay as a write relay. Another host sees other delays.")
                   + W.table(cols, rows, form="compare", dense=True),
                   aside=f"measured from {VANTAGE}", span=12,
                   source=W.src(["bb.relay_lag"], json="/v1/stats/relays/wss/relay.damus.io?since=2026-09&until=2026-11",
                                sql="SELECT month, from_ms, to_ms, events\nFROM bb.relay_lag\nWHERE relay_url = 'wss://relay.damus.io' AND month >= '2026-09-01'\nORDER BY month, from_ms;"))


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
# received.last_24h: the found of the live and req sessions that ended in the last 24 h; the neg sessions (the hourly revisits
# and the audit) list ids: announced, apart (api.md#res-relay)
RECEIVED24 = sum(s[7] for s in SESSIONS24 if s[6] and s[1] in ("live", "req"))     # events received, 24 h: repeats included
ANNOUNCED24 = sum(s[7] for s in SESSIONS24 if s[6] and s[1] == "neg")
RECEIVED_TOTAL, ANNOUNCED_TOTAL = 352_118_407, 1_904_220_331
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
                   W.table(cols, rows, form="list", size="mid", dense=True),
                   aside=f"since {W.day('2026-12-02')}", span=12,
                   source=W.src(["bb.session"], json=f"{JSON}/-/sessions?since=1796169600",
                                sql="SELECT method, status, count() AS sessions\nFROM bb.session\n"
                                    "WHERE relay_url = 'wss://relay.damus.io' AND started >= now() - INTERVAL 7 DAY\nGROUP BY method, status;"))


def summary_blocks(health="relay-health-damus", success=None, operator=None, reach=True, extra=""):
    """The Summary of a collected relay: the fact sheet beside its health and its events, then what only this relay
    gave, and the block for the operator of the relay. extra: a block of a later release, after the health (the
    reach of 30 days, v0.10)."""
    # before reach has data the open success of 7 days is the first figure of the page: the health block does not say it again
    success = success if (success is not None or reach) else ""
    return W.grid('<div class="stack c-5">' + factsheet(reach=reach) + soh_block() + "</div>",
                  '<div class="stack c-7">' + health_block(health, success=success) + extra + seen_block() + "</div>",
                  operator or operator_block())


DESCRIPTION = "up · reachable 99.9 % of 696 h measured in 30 days · 31.4 M events seen in 30 days. As of 2026-12-09."
DESCRIPTION_BEFORE = "up · open 88 ms (median, 24 h) · 31.4 M events seen in 30 days. As of 2026-12-09."


def summary():
    made = [JSON, "/v1/stats/relays/wss/relay.damus.io", "/v1/meta"]
    body = (header(S.RELAY, damus_facts(), JSON, [LIMITED], answer=damus_answer())
            + figures() + tabs("summary") + summary_blocks())
    before = (header(S.RELAY, damus_facts(), JSON, [LIMITED], answer=damus_answer(reach=False))
              + figures(reach=False) + tabs("summary") + summary_blocks(reach=False))
    return [W.Page("relay.html", BASE, "Relay relay.damus.io", body, place="Relays", json=made, operator=False, public=True,
                   cli="bigbrotr relay show wss://relay.damus.io", state="an anonymous reader, a healthy collected relay",
                   share_title=share_title(S.RELAY), description=DESCRIPTION),
            W.Page("relay-before-reach.html", BASE, "Relay relay.damus.io", before, place="Relays", json=made, operator=False, public=True,
                   cli="bigbrotr relay show wss://relay.damus.io",
                   state="before relay reach has data: the answer starts with the health word, the first figure is the open success of 7 days",
                   share_title=share_title(S.RELAY), description=DESCRIPTION_BEFORE)]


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
    body = (header(S.RELAY, damus_facts(), f"{JSON}/-/checks", answer=damus_answer())
            + figures() + tabs("checks") + W.grid(latest_checks())
            + W.filters([("check", [("all", f"{BASE}?view=checks", True, None)] + [(t, f"{BASE}?view=checks&type={t}", False, None) for t in
                                    ("open", "read", "write", "nip11", "http", "dns", "ssl", "net", "geo", "live")]),
                         ("since", [("24 h", f"{BASE}?view=checks&since=1796726537", True, None), ("7 d", f"{BASE}?view=checks&since=1796208137", False, None),
                                    ("30 d", f"{BASE}?view=checks&since=1794220937", False, None)])])
            + W.block("list", "Checks, newest first",
                      W.table(cols, rows, form="list", size="wide", dense=True)
                      + W.cap("The round 1734 <code>open</code> failed with HTTP 503 while the live socket of this installation "
                              "was open to the host: the round counts as <b>limited</b>, not failed, and the health stays.")
                      + W.pager(f"1–{len(items)}{SEP}newest first", f"{BASE}?view=checks&since=1796726537&cursor=" + W.cursor([ms_of("2026-12-09 " + items[-1][-1]), items[-1][0]], "e19b")),
                      aside="census rows",
                      source=W.src([], json=f"{JSON}/-/checks?since=1796726537", words="the <code>checks</code> rows: no view", pg=True)))
    return W.Page("relay-checks.html", f"{BASE}?view=checks", "Checks of relay.damus.io", body, place="Relays", json=f"{JSON}/-/checks",
                  operator=False, public=True,
                  cli="bigbrotr relay show wss://relay.damus.io --checks", share_title=share_title(S.RELAY, "checks"),
                  state="tab Checks: the latest checks, then every check")


def collection_view():
    """The tab Collection: what this installation has from the relay. Removals by cause, the arrival delay, the
    history coverage; from v0.8 the three analytics blocks stand after Removals."""
    body = (header(S.RELAY, damus_facts(), f"/v1/stats/relays/wss/relay.damus.io", answer=damus_answer())
            + figures() + tabs("collection") + W.grid(removals_block(), delay_block(), history_block()))
    return W.Page("relay-collection.html", f"{BASE}?view=collection", "Collection of relay.damus.io", body, place="Relays",
                  json=["/v1/stats/relays/wss/relay.damus.io", f"/v1/coverage?relay={S.RELAY}"], operator=False, public=True,
                  cli="bigbrotr stats relay wss://relay.damus.io", share_title=share_title(S.RELAY, "collection"),
                  state="tab Collection: removals by cause, arrival delay, history coverage")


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
        rows.append([d(sid), W.lens("session_status", status), d(meth), d(acc), win, ran, *counts])
    cols = [C("Session", "key"), C("Status", "state", r=True), C("Method", "val"), C("Access", "val"), C("Window", "words", k="window"),
            C("Ran", "words", k="ran"), C("Found", "num"), C("Missing", "num")]
    body = (header(S.RELAY, damus_facts(), f"{JSON}/-/sessions", answer=damus_answer())
            + figures() + tabs("sessions") + W.grid(sessions_block())
            + W.filters([("method", [("all", f"{BASE}?view=sessions", True, None)] + [(m, f"{BASE}?view=sessions&method={m}", False, None) for m in ("live", "req", "neg")]),
                         ("status", [("all", f"{BASE}?view=sessions", True, None)] + [(s, f"{BASE}?view=sessions&status={s}", False, None) for s in MEANING])])
            + W.block("list", "Sessions, newest first",
                      W.table(cols, rows, form="list", size="wide", dense=True)
                      + W.cap("A <code>req</code> or <code>neg</code> window is a span of <code>created_at</code>; a live session "
                              f"covers the time it read the socket. The hourly <code>neg</code> revisit reads the last {q(48, 'h')}; the <code>neg</code> audit <span class=\"d\">{AUDIT_ID}</span> ended <code>inconsistent</code>: "
                              "a spot check found an id it called absent, so it covers nothing and is asked again.")
                      + W.pager(f"1–{len(items)}{SEP}newest first", f"{BASE}?view=sessions&limit=10&cursor=" + W.cursor([ms_of(items[-1][5]), items[-1][0]], "7c40")),
                      source=W.src(["bb.session"], json=f"{JSON}/-/sessions",
                                   sql="SELECT id, method, access, t_from, t_to, started, ended, found, missing, status\n"
                                       "FROM bb.session\nWHERE relay_url = 'wss://relay.damus.io'\nORDER BY started DESC\nLIMIT 10;")))
    return W.Page("relay-sessions.html", f"{BASE}?view=sessions", "Sessions of relay.damus.io", body, place="Relays",
                  json=f"{JSON}/-/sessions", cli="bigbrotr relay show wss://relay.damus.io --sessions", operator=False, public=True,
                  share_title=share_title(S.RELAY, "sessions"),
                  state="tab Sessions: sessions by status, then every session")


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
    body = (header(S.RELAY, damus_facts(), f"{JSON}/-/nip11", answer=damus_answer())
            + figures() + tabs("docs")
            + W.grid(nip11_block(span=12),
                W.block("doc", "The current document",
                        W.say(f"As the relay serves it at <code>https://relay.damus.io</code> with "
                              "<code>Accept: application/nostr+json</code>, shown as escaped text. Declared, not measured.")
                        + f'<pre class="code"><code>{W.esc(DOC)}</code></pre>',
                        aside=f"fetched {W.at(NIP11_AT)}", span=7,
                        source=W.src(["bigbrotr.docs"], json=f"{JSON}/-/nip11/4f1c9a2e77d0", sql="SELECT d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\nWHERE h.relay_url = 'wss://relay.damus.io'\nORDER BY h.day DESC\nLIMIT 1;")),
                W.block("diff", f"What changed on {W.day('2026-11-30')}",
                        W.table(dcols, drows, form="list", size="", dense=True)
                        + W.cap("Fields the relay changed between the two versions; volatile fields left out."),
                        span=5, source=W.src(["bigbrotr.docs"], json=f"{JSON}/-/nip11", sql="SELECT DISTINCT d.sha256, d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\nWHERE h.relay_url = 'wss://relay.damus.io'\nORDER BY d.first_at DESC;")),
                W.block("versions", "Versions",
                        W.table(cols, rows, form="list", size="", dense=True),
                        span=12, source=W.src(["bigbrotr.docs"], json=f"{JSON}/-/nip11", sql="SELECT DISTINCT d.sha256, d.first_at, d.body\nFROM bb.relay_health_day h\nJOIN bigbrotr.docs d ON d.sha256 = h.doc\nWHERE h.relay_url = 'wss://relay.damus.io'\nORDER BY d.first_at DESC;"))))
    return W.Page("relay-docs.html", f"{BASE}?view=docs", "NIP-11 documents of relay.damus.io", body, place="Relays",
                  json=f"{JSON}/-/nip11", operator=False, public=True, share_title=share_title(S.RELAY, "documents"),
                  state="tab Documents: the NIP-11 document and its versions")


# ---------------------------------------------------------------- states
BG = "wss://relay.nostr.bg"
BG_PATH = W.relay_path(BG)
BG_JSON = "/v1/relays/wss/relay.nostr.bg"
RB, OB, RDB = _health(9, refused_from=datetime(2026, 12, 2, tzinfo=UTC), open_ms=118, read_ms=171, per_day=48)   # history only: no socket
CHARTS["relay-health-bg"] = {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-bg", "asof": S.AS_OF,
                             "data": {"days": DAYS, "rounds": RB, "open": OB, "read": RDB, "relay": "relay.nostr.bg",
                                      "stopped": "census stopped: unknown", "gap_words": "refused: no time",
                                      "below": "UTC days, 2026, the last 30 closed · from 12-02 every attempt refused; the host paused between them",
                                      "caption": "Census rounds of relay.nostr.bg per day, by outcome: 48 a day, one every 30 min, "
                                                 "as no collect socket delivers. From 2026-12-02 the relay answers every new connection "
                                                 "with HTTP 429: the host is paused, up to 6 h, so the census tries about 4 times a "
                                                 "day. Refused rounds are not judged; the health stays as it was."}}
API["relay-health-bg"] = health_api(BG, BG_JSON)


BG_ROW = S.ROW[BG]
NEXT_TRY = "2026-12-09 11:12:10Z"            # the end of the host pause: 6 h after the last refused attempt




# the days before the refusals hold what was seen; from 2026-12-02 no session opens: hatched, never zero
_BG_KNOWN = sum(1 for x in SEEN_X if x < datetime(2026, 12, 2, tzinfo=UTC))
BG_DAYS = _to_total(_days(11, BG_ROW["events_30d"] / _BG_KNOWN)[:_BG_KNOWN], BG_ROW["events_30d"]) + [None] * (len(SEEN_X) - _BG_KNOWN)
CHARTS["relay-days-bg"] = {"form": "columns", "src": ["bb.relay_day"], "api": "relay-days-bg", "asof": S.AS_OF,
                           "data": {"days": SEEN_X, "values": BG_DAYS, "what": "Events seen on relay.nostr.bg per created_at day",
                                    "above": "events", "below": "`created_at` day (UTC), 2026; hatched: refused, no session since 12-02",
                                    "missing": "refused: no session since 2026-12-02",
                                    "tip": "events", "col_day": "Day", "col_value": "Events", "height": 96}}
API["relay-days-bg"] = (BG_JSON,
                        "SELECT day, events\nFROM bb.relay_day\nWHERE relay_url = 'wss://relay.nostr.bg' AND day >= today() - 30\nORDER BY day;")


def bg_seen():
    return W.block("seen", "Events seen, 30 days", W.chart("relay-days-bg"),
                   aside=f"complete to {W.day(S.COMPLETE_TO)}", span=12)






def refused_gaps():
    """The blocks of a collected relay that have nothing new while it refuses: what is missing, why, what to do."""
    gone = W.unknown(f"nothing since {W.day('2026-12-02')}")
    body = (W.table([C("Block", "words"), C("Now", "state", k="now", cls="br"), C("Why", "words", br=True)], [
                ["Events seen, 30 days", gone, "no session reads: every try of collect ends <code>refused</code> at the "
                                               "connection; the events before stay counted"],
                ["Arrival delay", gone, "no event arrives live, so there is no delay to measure"],
                ["Sessions", gone, f"each try ends <code>refused</code> and covers nothing; the last ones are on {a(BG_PATH + '?view=sessions', 'Sessions')}"]],
                    form="list", size="mid", dense=True)
            + W.say(f"Nothing to do on this side: the census tries again when the host pause ends, at "
                    f"{W.at(NEXT_TRY)}. If every round stays refused until {W.day('2027-01-01')}, 30 days after the first, the relay "
                    "becomes <code>dormant</code>; one answered "
                    "round ends the run."))
    return W.block("gaps", "While it refuses", body, aside="what is missing, why, what to do", span=12,
                   source=W.src(["bb.session"], json=f"{BG_JSON}/-/sessions",
                                sql=f"SELECT id, method, status, started, ended\nFROM bb.session\nWHERE relay_url = '{BG}'\n"
                                    "ORDER BY started DESC\nLIMIT 10;"))


def refused():
    refusal = W.unknown(f'refuses this installation since {W.day("2026-12-02")} (HTTP {d(429)}; host paused until {W.at(NEXT_TRY[:16])})')
    facts = [W.lens("relay_state", "active"), refusal, d("clearnet"), "collected: <code>history</code>",
             f'known since {W.day("2023-02-14")}']
    words = [f"Every new connection gets HTTP 429. A refusal never changes the health: the census gives no result for a relay "
             f"that refuses it. If every round stays refused until {W.day('2027-01-01')}, the relay becomes "
             "<code>dormant</code>."]
    share, measured, unk, ref = reach_of(BG)
    soh_events, soh_share, _ = BG_ROW["soh"]
    unx, aud = BG_ROW["removals"]
    answer = (f"Reachable {W.pct(share)} of {hours(measured)} in 30 days, before it refused{SEP}no open check answered in 24 h{SEP}"
              f"{n(BG_ROW['events_30d'])} events seen in 30 days, all before {W.day('2026-12-02')}{SEP}"
              f"declared by {n(S.DIRECTORY[BG]['declared_by'])} authors")
    figs = W.provisional("q-119") + W.figs([
        reach_fig(BG),
        ("Open, median 24 h", W.unknown("no ok open check"), f"the {n(4)} attempts of 24 h were refused: HTTP {d(429)}, no Retry-After"),
        ("Events seen, 30 d", n(BG_ROW["events_30d"]), f"all before {W.day('2026-12-02')}"),
        ("Keeps", W.unknown("no limit seen"), "measured: the oldest event asked for was returned; declares no retention"),
    ], "The relay in four numbers")
    sheet = W.provisional("q-119", "I7") + W.block("sheet", "Fact sheet", W.factsheet([
        ("Reach", [f"reachable {W.pct(share)} of {hours(measured)} measured{SEP}{hours(ref)} refused{SEP}{hours(unk)} unknown",
                   f"open {q(118, 'ms')}{SEP}read {q(171, 'ms')} (medians of 30 days, before the refusals)",
                   f'measured from {VANTAGE} ({a("/about", "About")})']),
        ("Access", ["open: no AUTH and no payment, as declared", "writes not tested: the write probe opens no connection during the pause",
                    f"<code>max_limit</code> {d(500)}"]),
        ("Keeps", ["no limit seen (measured)", "declares no retention",
                   f"gone with no cause in the record: {small_pct(unx / aud)} of {n(aud)} ids"]),
        ("Holds", [f"{n(BG_ROW['events_30d'])} events seen in 30 days", f"on no other relay: {W.pct(soh_share)} of its events of {d(S.MONTH)}"]),
        ("Who writes there", [f"declared by {n(S.DIRECTORY[BG]['declared_by'])} authors"]),
        ("Software", [f"strfry {d('0.9.6')}, as declared", f"declares NIPs {d('11 77')}", f"tested here: {d('11')}"]),
    ]), aside=f"as of {W.asof()}", span=5,
        source=W.src(["bb.relay", "bb.relay_check_latest", "bb.relay_reach(30)"], json=BG_JSON,
                     sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{BG}';"))
    op = operator_block(BG, BG_JSON, span=12,
                        last24=f"{n(0)} sockets open{SEP}{n(4)} connection attempts, each refused{SEP}{n(0)} events received",
                        first=f"The relay refuses this installation since {W.day('2026-12-02')} (HTTP {d(429)}). The pause is "
                              f"respected: no request until {d('11:12Z')}.")
    soh = W.block("soh", f"On no other relay, {d(S.MONTH)}",
                  W.figs([("Share of the relay's events", W.pct(soh_share), f"{n(soh_events)} events of the month")], "On no other relay")
                  + W.say(f"Among {n(S.RELAYS_COVERED)} relays that covered {d(S.MONTH)}. The month was read before the refusals."),
                  span=5, source=W.src(["bb.seen_on_no_other", "bb.coverage_month"], json=f"/v1/stats/relays/wss/relay.nostr.bg?since={S.MONTH}&until={S.MONTH}",
                                       sql=f"SELECT declared, events\nFROM bb.seen_on_no_other\nWHERE relay_url = '{BG}' AND month = 202611;"))
    body = (header(BG, facts, BG_JSON, words, answer=answer)
            + figs + tabs("summary", BG_PATH)
            # the block of this state leads; then the order of every relay page
            + W.grid(refused_gaps(), '<div class="stack c-5">' + sheet + soh + "</div>",
                     '<div class="stack c-7">' + health_block("relay-health-bg", url=BG, success=f"Open success, 7 days: {n(0)} of {n(26)} "
                     f"rounds attempted; {n(26)} refused; the other rounds were skipped while the host was paused.") + bg_seen() + "</div>", op))
    return W.Page("relay-refused.html", BG_PATH, "Relay relay.nostr.bg", body, place="Relays", json=BG_JSON, operator=False, public=True,
                  cli=f"bigbrotr relay show {BG}", state="a relay that refuses this installation", share_title=share_title(BG))


DORMANT = "wss://relay.nostrich.de"
DORMANT_PATH = W.relay_path(DORMANT)
DORMANT_JSON = "/v1/relays/wss/relay.nostrich.de"


# down from 2026-11-05: a round every 30 min until the relay is dormant (2026-11-12 13:30), then one re-check a day
_DORMANT_AT = datetime(2026, 11, 12, tzinfo=UTC)
DORMANT_ROUNDS = [None if f"{x:%m-%d}" == STOPPED else
                  {"answered": 0, "limited": 0, "refused": 0, "failed": 48 if x < _DORMANT_AT else 27 if x == _DORMANT_AT else 1, "unknown": 0}
                  for x in DAYS]
DORMANT_FAILED = sum(r["failed"] for r in DORMANT_ROUNDS if r)
CHARTS["relay-health-dormant"] = {"form": "relay-health", "src": ["bb.relay_health_day"], "api": "relay-health-dormant", "asof": S.AS_OF,
                                  "data": {"days": DAYS, "rounds": DORMANT_ROUNDS, "open": [None] * 30, "read": [None] * 30,
                                           "relay": "relay.nostrich.de", "stopped": "census stopped: unknown",
                                           "below": "UTC days, 2026, the last 30 closed · from 11-13 one re-check a day · 11-21: census stopped: unknown",
                                           "caption": "Census rounds of relay.nostrich.de per day, by outcome. Every round failed: 48 a day "
                                                      "while the relay was active and down, one a day since it is dormant. No round "
                                                      "gave an open or a read time."}}
API["relay-health-dormant"] = health_api(DORMANT, DORMANT_JSON)


def dormant_sheet():
    """The fact sheet of a relay that is not collected: the groups of the census have what it saw last, the groups of
    the record say "not collected" (web.md#relay)."""
    last = f"in its last document, {W.day('2026-11-05')}"
    nc = W.unknown("not collected")
    return W.block("sheet", "Fact sheet", W.factsheet([
        ("Reach", [f"no round answered since {W.at('2026-11-05 13:30Z')}", "open, read: no time in 30 days",
                   f'measured from {VANTAGE} ({a("/about", "About")})']),
        ("Access", [f"open: no AUTH and no payment, as declared {last}", "writes not tested: no connection opens"]),
        ("Keeps", [nc]),
        ("Holds", [nc]),
        ("Who writes there", [f"declared by {n(1_204)} authors"]),
        ("Software", [f"strfry {d('0.9.7')}, as declared {last}", f"declares NIPs {d('11 77')}"]),
    ]), aside=f"as of {W.asof()}", source=W.src(["bb.relay", "bb.relay_check_latest", "bb.relay_declared"], json=DORMANT_JSON,
        sql=f"SELECT type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url = '{DORMANT}';"))


def dormant_record():
    """The blocks of the record on every tab: nothing new is collected, and what was stored before stays."""
    nc = W.unknown("not collected")
    tab = lambda view, words: a(f"{DORMANT_PATH}?view={view}", words)       # noqa: E731
    rows = [["On no other relay", "Summary", nc, f"the months to {d('2026-10')}"],
            ["Removals by cause", tab("collection", "Collection"), nc, f"the audits to {W.day('2026-11-05')}"],
            ["Arrival delay", tab("collection", "Collection"), nc, f"the months to {d('2026-11')}"],
            ["History coverage", tab("collection", "Collection"), nc, "the windows that were asked before"],
            ["Sessions", tab("sessions", "Sessions"), nc, f"the sessions to {W.day('2026-11-05')}"]]
    return W.block("record", "The record of this relay",
                   W.table([C("Block", "words"), C("Tab", "words", k="tab"), C("Now", "state", k="now", cls="br"),
                            C("What stays", "words", k="stays", br=True)], rows, form="list", size="mid", dense=True)
                   + W.cap("Collect contacts only active relays, so nothing new comes. What was stored before stays on its tab, with its dates."),
                   aside="not collected while dormant", span=12,
                   source=W.src(["bb.session"], json=f"{DORMANT_JSON}/-/sessions",
                                sql=f"SELECT id, method, status, started, ended\nFROM bb.session\nWHERE relay_url = '{DORMANT}'\n"
                                    "ORDER BY started DESC\nLIMIT 10;"))


def dormant_seen():
    return W.block("seen", "Events seen",
                   W.figs([("Seen in 30 days", W.unknown("not collected"), "collect contacts only active relays"),
                           ("Last sighting", W.day("2026-11-05"), f"at {d('13:29:58Z')}, live session {d('80402114')}")], "Events seen")
                   + W.say(f"The stored sightings stay: {W.big(2_402_118)} events were seen on this relay before it went "
                           "dormant."),
                   span=12, source=W.src(["bb.relay_day"], json=f"/v1/stats/relays/wss/relay.nostrich.de?since=2026-11&until=2026-11",
                                        sql=f"SELECT day, events\nFROM bb.relay_day\nWHERE relay_url = '{DORMANT}'\nORDER BY day DESC\nLIMIT 30;"))








def dormant():
    facts = [f'{W.lens("relay_state", "dormant")} (down since {W.day("2026-11-05")})',
             f'{W.unknown("unknown")} <span class="muted">(only an active relay has a health word)</span>',
             d("clearnet"), "not collected while dormant: collect contacts only active relays",
             f'known since {W.day("2023-04-02")}']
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
    answer = (f"No round answered since {W.at('2026-11-05 13:30Z')}{SEP}dormant since {W.day('2026-11-12')}{SEP}"
              "checked again once a day; one answered round makes it active")
    op = operator_block(DORMANT, DORMANT_JSON, span=12,
                        last24=f"{n(0)} sockets{SEP}{n(1)} re-check: open, nip11, dns and ssl together{SEP}{n(0)} events received")
    body = (header(DORMANT, facts, DORMANT_JSON, answer=answer)
            + nums + tabs("summary", DORMANT_PATH)
            + W.grid('<div class="stack c-5">' + dormant_sheet() + "</div>",
                     '<div class="stack c-7">' + health_block("relay-health-dormant", url=DORMANT, success=f"Open success, 7 days: {n(0)} of "
                     f"{n(7)} rounds attempted.") + dormant_seen() + "</div>",
                     dormant_record(),
                     W.block("checks", "Re-checks, newest first", W.table(CHECK_COLS, [[d(r[0])] + r[1:] for r in rows], form="list",
                                                                            size="mid", dense=True),
                             aside="once a day", span=12,
                             source=W.src([], json=f"{DORMANT_JSON}/-/checks?since={1796812937 - 7 * 86400}",
                                          words="the <code>checks</code> rows: no view", pg=True)),
                     op))
    return W.Page("relay-dormant.html", DORMANT_PATH, "Relay relay.nostrich.de", body, place="Relays", json=DORMANT_JSON,
                  operator=False, public=True, cli=f"bigbrotr relay show {DORMANT}", state="a dormant relay: down for 7 days",
                  share_title=share_title(DORMANT))


def stale():
    facts = damus_facts(health=f'{W.unknown("unknown")}{SEP}last check at {W.at("2026-12-09 08:51Z")}')
    note = W.notice("warn", "The census is behind: health unknown",
                    f"The last census check of this relay ran {q(1, 'h')} {q(51, 'min')} ago, more than 3 × its check interval ({q(1, 'h')} {q(30, 'min')}). "
                    "A health word that old is not shown as current: it reads <code>unknown</code> until a new check runs. "
                    "The live socket of collect still delivers.",
                    ways=["bigbrotr census status", "docker compose ps census"])
    body = (header(S.RELAY, facts, JSON, [LIMITED], notes=note,
                   answer=damus_answer(f"open {q(88, 'ms')} (median, 24 h; last measured {d('08:38Z')})"))
            + figures(open_sub=f"last measured {d('08:38Z')}") + tabs("summary")
            + summary_blocks(success=f"Open success, 7 days: {n(328)} of {n(332)} rounds attempted; {n(2)} limited, {n(0)} refused, "
                                     f"{n(2)} unknown are left out."))
    return W.Page("relay-stale.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON, operator=False, public=True,
                  cli="bigbrotr relay show wss://relay.damus.io", state="the census is behind: health unknown", share_title=share_title(S.RELAY))


KNOWN = "ws://mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion"
KNOWN_PATH = W.relay_path(KNOWN)
KNOWN_JSON = "/v1/relays/ws/mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion"
LIST_N = 12                     # this page is of an installation that collects a list of 12 relays (sample.CONFIG_OF)


def not_collected():
    """A known relay with collected false (web.md#relay): here outside a `[collect] relays` list, so no session reads it
    and no census round checks it: "not collected" on every block of the record, "not measured by this installation"
    on the census blocks."""
    nm, nc = "not measured by this installation", "not collected"
    facts = [W.lens("relay_state", "active"), W.unknown(nm), d("tor"),
             f"<b>not collected</b>: <code>[collect] relays</code> is a list of {n(LIST_N)} relays that does not name it",
             f'known since {W.day("2026-08-19")}']
    note = W.notice("note", "Not collected, not measured: the relay is outside the list",
                    f"This installation reads and checks only the {n(LIST_N)} relays of <code>[collect] relays</code>. It "
                    "knows this relay from the registry, so the relay has a page, but no session reads it and no census "
                    "round checks it. That is “not collected” and “not measured by this installation”, never “empty” "
                    "or “down”.",
                    ways=[f'[collect] relays: add "{KNOWN}"', "bigbrotr config check", "docker compose restart collect census"])
    nums = W.figs([
        ("Reachable, 30 d", W.unknown(nm), "no census round checks it"),
        ("Open, median 24 h", W.unknown(nm), "no census round checks it"),
        ("Events seen, 30 d", W.unknown(nc), "outside the list"),
        ("Keeps", W.unknown(nc), "outside the list"),
    ], "The relay in four numbers")
    rows = [[w, W.unknown(nc if rec else nm)] for w, rec in [
        ("Fact sheet: reach, access, software", False), ("Health, 30 days", False), ("Checks", False), ("Documents", False),
        ("Events seen, 30 days", True), ("On no other relay", True), ("Removals by cause", True), ("History coverage", True),
        ("Sessions", True)]]
    blocks = W.block("blocks", "The blocks of the relay page",
                     W.table([C("Block", "words"), C("Here", "state", k="here", cls="br")], rows, form="list", size="mid", dense=True)
                     + W.cap("The census blocks read “not measured by this installation”; the blocks of the record read "
                             "“not collected”."),
                     span=12, source=W.src(["bb.relay"], json=KNOWN_JSON,
                                           sql=f"SELECT url, state, health\nFROM bb.relay\nWHERE url = '{KNOWN}';"))
    op = operator_block(KNOWN, KNOWN_JSON, span=12, last24=f"{n(0)} sockets{SEP}{n(0)} checks{SEP}{n(0)} events received: "
                        "the relay is outside the list, so this installation sends it nothing")
    body = (header(KNOWN, facts, KNOWN_JSON, notes=note)
            + nums + tabs("summary", KNOWN_PATH)
            + W.grid(blocks, op))
    return W.Page("relay-not-collected.html", KNOWN_PATH, "Relay mlzqqphw…te63hyzr.onion", body, place="Relays", json=KNOWN_JSON,
                  operator=False, public=True,
                  cli=f"bigbrotr relay show {KNOWN}", state="a known relay outside the [collect] relays list: not collected, not measured",
                  share_title=share_title(KNOWN))


MONITOR = W.MONITOR


def monitor_only():
    facts = [W.lens("relay_state", "active"), W.lens("relay_health", "up"), d("clearnet"),
             "<b>not collected</b>: this installation runs only the census", f'known since {W.day("2024-03-11")}']
    share, measured, _, _ = reach_of(S.RELAY)
    nc = W.unknown("not collected")
    figs = W.figs([
        reach_fig(S.RELAY),
        ("Open, median 24 h", q(88, "ms"), f"read {q(131, 'ms')}"),
        ("Events seen, 30 d", nc, "this installation runs only the census"),
        ("Keeps", nc, f"not measured{SEP}declares {q(90, 'd')} for kinds {d(1)} and {d(7)}"),
    ], "The relay in four numbers")
    record = W.notice("note", "Events seen, on no other relay, removals, history: not collected",
                      "<code>collection.roles</code> is <code>[\"census\"]</code> in <code>/v1/meta</code>: this installation "
                      "asks no relay for events, so it has no sightings, sessions or audits. The census checks every relay.",
                      ways=W.MONITOR_WAYS)
    answer = (f"Reachable {W.pct(share)} of {hours(measured)} in 30 days{SEP}open {q(88, 'ms')} (median, 24 h){SEP}"
              "open to read and write")
    op = operator_block(last24=f"{n(0)} sockets{SEP}{n(47)} checks{SEP}{n(0)} events received: the census asks for one event a round")
    body = (header(S.RELAY, facts, JSON, notes=record, answer=answer)
            + figs + tabs("summary")
            + W.grid('<div class="stack c-5">' + factsheet(census_only=True) + "</div>",
                     '<div class="stack c-7">' + health_block("relay-health-damus-census", success=f"Open success, 7 days: {n(333)} of "
                     f"{n(336)} rounds attempted; {n(3)} unknown are left out.") + "</div>", op))
    return W.Page("relay-monitor-only.html", BASE, "Relay relay.damus.io", body, place="Relays", json=JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="monitor only: the census, no collection", share_title=share_title(S.RELAY),
                  disabled=W.MONITOR_OFF)


def alias():
    url = "wss://relay.damus.io/nostr"
    body = (W.crumb([("Relays", "/relays"), ("List", "/relays")]) + W.title("Relay", ent=W.esc(url), json="/v1/relays/wss/relay.damus.io/nostr")
            + W.lede(f'Alias of {W.relay(S.RELAY)}, tested on {W.day("2026-11-19")}.')
            + W.src(["bb.relay"], json="/v1/relays/wss/relay.damus.io/nostr",
                    sql="SELECT url, alias_of_url\nFROM bb.relay\nWHERE url = 'wss://relay.damus.io/nostr';"))
    return W.Page("relay-alias.html", "/relays/wss/relay.damus.io/nostr", "Relay relay.damus.io/nostr", body, place="Relays",
                  json="/v1/relays/wss/relay.damus.io/nostr", cli=f"bigbrotr relay show {url}", operator=False, public=True,
                  state="an alias: a registry URL counted under another relay", share_title=share_title(url))


def pages():
    return summary() + [checks_view(), collection_view(), sessions_view(), docs_view(), refused(), stale(), not_collected(), dormant(),
                        monitor_only(), alias()]
