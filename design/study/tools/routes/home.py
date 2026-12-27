"""Home (`/`): how large and how alive the network is as this installation sees it, what it is made of, and what changed
(web.md#home).

In order: the title, the box, the headline numbers (each with its change and its periods as small columns), the events
of the last 30 days beside the families of the month, "What changed", the entry points. Every value is a field of one
document; the page computes nothing.

Files: home-public.html (an anonymous reader, public mode), index.html (a token holder), home-low-coverage.html (the
month is flagged low coverage), home-demo.html (the demo snapshot), home-store-down.html (ClickHouse does not answer),
home-monitor-only.html (the census without collect), home-first-start.html (before the first complete month).
"""
import random
import re
from datetime import datetime, timedelta, timezone

import sample as S
import web as W
from web import SEP, a, d, n, q

UTC = timezone.utc


def _days():
    rnd = random.Random(11)
    start = datetime(2026, 11, 9, tzinfo=UTC)
    days = [start + timedelta(days=i) for i in range(30)]
    vals = [int(1_930_000 + rnd.gauss(0, 90_000) + (140_000 if dd.weekday() >= 5 else 0)) for dd in days]
    vals[19] = 2_391_407          # 2026-11-28: a busy day
    vals[-1] = S.EVENTS_DAY       # 2026-12-08: the day that the other pages name
    return {"days": days, "values": vals}


DAYS = _days()
PREV = "2026-10"                                    # the month before the last complete month
EVENTS_PREV = S.EVENTS_MONTH[PREV]                  # 56.0 M: the change of tile 1 is against it
EVENTS_PREV_WEEK_AGO = 55_309_368                   # the same month as it was counted a week ago ("What changed")
KEYS_PREV = 423_004
# 13 months to the last complete month; a month with low coverage is no point of the line (a hatched gap)
MONTHS13 = ["2025-11"] + list(S.EVENTS_MONTH)
EVENTS13 = [None if (m == "2025-11" or S.low_coverage(m)) else v for m, v in zip(MONTHS13, [29_804_551] + list(S.EVENTS_MONTH.values()))]
KEYS13 = [None, None, 371_204, 362_118, None, 388_402, 395_110, 399_871, 408_330, 414_902, 418_511, KEYS_PREV, S.ACTIVE_MONTH]
GONE13 = [None, None, 0.0014, 0.0012, None, 0.0013, 0.0010, 0.0011, 0.0009, 0.0012, 0.0010, 0.0012, 0.0011]
# relays that answered per census day, 30 days; the census did not run on 2026-11-21 (the relay page says the same)
UP30 = [1_284, 1_290, 1_287, 1_292, 1_295, 1_289, 1_293, 1_296, 1_291, 1_288, 1_294, 1_297, None, 1_290, 1_293, 1_298, 1_295,
        1_299, 1_302, 1_296, 1_300, 1_303, 1_298, 1_301, 1_304, 1_299, 1_297, 1_302, 1_300, S.HEALTH["up"]]

CHARTS = {
    "home-events-day": {"form": "columns", "src": ["bb.kind_day"], "api": "home-events-day", "asof": S.AS_OF,
                        "data": dict(DAYS, what="Events seen by day",
                                     above="events (M)", below="date of the event (UTC), 2026", tip="events",
                                     col_day="Day", col_value="Events", height=96)},
    "home-small-events": {"form": "small", "data": {"what": "Events seen by month", "labels": MONTHS13, "values": EVENTS13, "none": "low coverage"}},
    "home-small-keys": {"form": "small", "data": {"what": "Keys that signed an event by month", "labels": MONTHS13, "values": KEYS13,
                                                  "none": "low coverage"}},
    "home-small-up": {"form": "small", "data": {"what": "Relays that answered by day", "col_label": "Day", "none": "not recorded", "values": UP30,
                                                "labels": [f"{day:%Y-%m-%d}" for day in DAYS["days"]]}},
}
CHARTS["home-events-day-demo"] = dict(CHARTS["home-events-day"], asof=datetime(2026, 12, 9, 0, 45, 3, tzinfo=UTC),
                                     snapshot=True, api="home-events-day")
CHARTS["home-events-day-stale"] = dict(CHARTS["home-events-day"], asof=datetime(2026, 12, 9, 10, 36, 39, tzinfo=UTC),
                                      stale=True, api="home-events-day")
API = {
    "home-events-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                        "SELECT day, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                        "GROUP BY day\nORDER BY day;"),
}

# the events of the month by family of kinds (the kind registry): name, a kind of the family, events
FAMILIES = [("Reactions", 7, 23_904_112), ("Notes", 1, 15_120_448), ("Profiles and lists", 0, 5_098_300),
            ("Gift wraps", 1059, 3_501_906), ("Reposts", 6, 2_204_117), ("Zaps", 9735, 1_480_003)]
OTHERS = S.COVERAGE_MONTH["events"] - sum(f[2] for f in FAMILIES)
CM = S.COVERAGE_MONTH

STALE = "2026-12-09 10:36:39Z"      # the store-down state: the as_of_ms of the last answers that serve keeps in memory
# the documents the home is made from: the summary (the headline numbers and what changed), the relays by health, the
# events of the month by family
HOME_JSON = ["/v1/stats/summary", "/v1/relays/count?by=health", "/v1/stats/events?by=family&period=month&month=2026-11&sort=events"]
SUMMARY = W.src(["bb.headline_log"], json="/v1/stats/summary", sql="SELECT name, period, value, counted_at\nFROM bb.headline_log\nORDER BY name, period;")
MONITOR_COUNTS = "/v1/relays/count?by=health&scope=known"
TITLE = "The Nostr network as this installation sees it"


def box_head(snapshot=False, only=None, off=None):
    """The title of the page and the box with its own label. only: what the box can still open in this state, said
    under it (no collect). off: why the box opens nothing."""
    hint = only or ("" if snapshot or off else "Never paste a secret key (<code>nsec</code>).")
    return (W.title(TITLE)
            + W.ubox(disabled="Search needs a running installation." if snapshot else off,
                     label="Open an event, an author, a relay or a kind")
            + (f'<p class="hint">{hint}</p>' if hint else ""))


def tile_relays(monitor=False):
    return dict(label="Relays up, now", num=a("/relays?scope=known&health=up" if monitor else "/relays?health=up", n(S.HEALTH["up"])),
                spark="home-small-up",
                lines=[f"of {n(S.COLLECTED)}, {n(S.HEALTH['down'])} down"])


def tiles(low=False):
    """The headline numbers. low: the document flags the month low coverage: the words stand beside the value of the
    events and of the keys, and no change is printed across the month."""
    m, prev = W.month(S.MONTH), W.month(PREV, year=False)
    flag = a("/coverage", "low coverage") if low else None

    def change(now, before, shown):
        return f"{prev}: {shown}" if low else W.change(now / before - 1, prev, shown)
    return W.tiles([
        dict(label=a("/stats/events?period=month", f"Events seen, {m}"), num=W.big(CM["events"]), flag=flag, spark="home-small-events",
             lines=[change(CM["events"], EVENTS_PREV, W.big(EVENTS_PREV))]),
        dict(label=a("/stats/authors?period=month", f"Keys that signed an event, {m}"), num=n(S.ACTIVE_MONTH), flag=flag, spark="home-small-keys",
             lines=[change(S.ACTIVE_MONTH, KEYS_PREV, n(KEYS_PREV))]),
        tile_relays()])


def changed():
    """What changed: each line one sentence with its two values. With no change the block is not there."""
    items = [f"The events of {W.month(PREV)} rose from {n(EVENTS_PREV_WEEK_AGO)} to {n(EVENTS_PREV)} after they were first counted."]
    return W.block("changes", "What changed", '<ul class="changes">' + "".join(f"<li>{x}</li>" for x in items) + "</ul>", source=SUMMARY)


def entry_points():
    return W.entries([("Relays", "find and compare", "/relays"), ("Statistics", f"{d(S.STATS_INDEX[0])} questions in {d(S.STATS_INDEX[1])} themes", "/stats"),
                      ("Coverage", "what was asked, and what was not", "/coverage"), ("About and method", "", "/about")])


def families(span=6):
    total = CM["events"]
    rows = [(a(f"/kinds?family={nm.lower().replace(' ', '-')}", nm), W.big(v), v / total, "") for nm, k, v in FAMILIES]
    body = W.ranked(("Family", "Events", ""), rows, rest=("others", W.big(OTHERS), OTHERS / total, ""))
    return W.block("by-family", f"Events by family of kinds, {W.month(S.MONTH)}", body, span=span,
                   source=W.src(["bb.kind_day"], json=HOME_JSON[2],
                                sql="SELECT kind, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-01' AND day < '2026-12-01'\n"
                                    "GROUP BY kind\nORDER BY events DESC;\n-- the family of each kind: GET /v1/kinds"))


def per_day(snapshot=False, stale=False, span=6):
    chart = "home-events-day" + ("-demo" if snapshot else "-stale" if stale else "")
    return W.block("days", "Events seen by day", W.chart(chart), span=span)


METHOD = W.how([
    f"An event counts in the day and in the month of its own date, and once, whatever the number of relays that had it. The numbers are "
    f"counted once a day, and complete to {W.day(S.COMPLETE_TO)}. An older month grows while the past of more relays is read.",
    "A month with low coverage: under 80 % of the relays collected in it were read for the whole of it, so no change is printed against it."])


def overview(snapshot=False, stale=False, low=False):
    """The home under the box. stale: ClickHouse does not answer; every number is the last value that serve read,
    and no number links to a page that would answer 503 (web.md#states). snapshot: static files, so an address
    with a query is no link."""
    first = (tiles(low) + "\n" + W.grid(per_day(snapshot, stale), families()) + "\n" + changed() + "\n")
    rest = '<div class="home-more">' + entry_points() + "</div>" + SUMMARY + METHOD
    body = first + rest
    if stale:
        body = body.replace(f"as of {W.asof()}", f"last known, as of {W.at(STALE)}")
        # a last known number is not a door to a live answer: only the status page and About stay links
        body = re.sub(r'<a href="(?!/status|status\.html|about\.html|/v1/|https://)[^"]*">(.*?)</a>', r"\1", body, flags=re.S)
    if snapshot:                    # static files: an address with a query has no file, so it is no link
        body = re.sub(r'<a href="(?!/v1/)[^"?]*\?[^"]*">(.*?)</a>', r"\1", body, flags=re.S)
    return body


def overview_monitor():
    """Monitor only: the census runs, collect does not (web.md#states). The tiles of events, keys and notes give way
    to one notice; the relay tile and the lines of the census stay."""
    return (W.tiles([tile_relays(monitor=True)])
            + W.notice("note", "This installation checks relays and collects no events",
                       f"Events, keys, coverage and every statistic of them are {W.unknown(W.MONITOR)}. "
                       "Every kind is <code>skip</code> in <code>[collect]</code>; a level for <code>default</code> or for a "
                       "kind starts collect. The counts start at its first complete insert day.")
            + W.src(["bb.relay"], json=MONITOR_COUNTS,
                    sql="SELECT health, count() AS relays\nFROM bb.relay\nWHERE url = canonical_url\nGROUP BY health;")
            + '\n<div class="home-more">' + entry_points() + "</div>")


def first_day():
    """Before the first complete month: what this installation has so far, and beside each number since when."""
    kinds = SEP.join(f'<span class="nowrap">{a(f"/kinds/{k}", f"kind {d(k)}")} ({name}) {W.big(v)}</span>'
                     for k, name, v in ((7, "reaction", 121_400), (1, "short text note", 84_210), (1059, "gift wrap", 40_118)))
    since = f"so far, since {d('10:41')} UTC"
    return (W.tiles([dict(label=a("/events", "Events stored"), num=n(412_806), lines=[since, f"{d('31.4')} new events a second now"]),
                     dict(label=a("/relays?health=up", "Relays up, now"), num=n(46), lines=[f"of {n(50)}, {n(4)} down"])])
            + W.notice("note", "No day is counted here yet",
                       "The numbers on this page are what this installation has so far, not yet numbers of the network. A day is "
                       f"counted after midnight UTC: come back at {W.at('2026-12-10 00:30Z')}.")
            + f'<div class="home-lines">{W.say(f"The largest kinds {since}: {kinds}")}'
            + W.say(f"The past: {n(3)} of {n(50)} relays done, {n(47)} begun{SEP}{a('/coverage', 'Coverage')}") + "</div>"
            + '\n<div class="home-more">' + entry_points() + "</div>" + SUMMARY)


DESCRIPTION = (f"{CM['events'] / 1e6:.1f} M events seen and {S.ACTIVE_MONTH:,} keys that signed an event in {S.MONTH}. "
               f"{S.HEALTH['up']:,} of {S.COLLECTED:,} collected relays up, on {S.ADDRESSES:,} addresses and {S.ADDRESSES_CDN} CDN addresses. "
               f"Data to {S.COMPLETE_TO}.")


def pages():
    share = dict(share_title=f"Nostr as seen by {S.IDENTITY_NAME} · BigBrotr", description=DESCRIPTION)
    out = [
        W.Page("home-public.html", "/", "Home", box_head() + "\n" + overview(), home=True, operator=False, json=HOME_JSON,
               public=True, state="an anonymous reader, public mode", **share),
        W.Page("index.html", "/", "Home", box_head() + "\n" + overview(), home=True, json=HOME_JSON, state="a token holder"),
        W.Page("home-low-coverage.html", "/", "Home", box_head() + "\n" + overview(low=True), home=True, operator=False,
               json=HOME_JSON, public=True, state="the last complete month is flagged low coverage: no change is printed across it", **share),
    ]
    out.append(W.Page("home-demo.html", "/", "Home", box_head(snapshot=True) + "\n" + overview(snapshot=True), home=True,
                      operator=False, snapshot="2026-12-09",
                      disabled={"Events": "not in the snapshot: the event list needs a running installation"},
                      as_of=W.at("2026-12-09 00:45"), state="the demo snapshot on the project site (web.md#demo)"))
    down = (box_head(off="Opens nothing while ClickHouse does not answer: every page it would open answers 503.") + "\n"
            + W.notice("warn", "ClickHouse does not answer",
                       f"These are the last numbers read, at {d('10:36:39Z')}: they are not current. Since "
                       f"{W.at('2026-12-09 10:36:41Z')} ClickHouse refuses connections, and every page that reads it answers "
                       f"{d(503)} <code>store-unavailable</code>.",
                       f"The status, configuration and about pages still answer: they read PostgreSQL and the file. "
                       f"{a('/status', 'Status')}",
                       ways=["docker compose ps clickhouse", "docker compose logs clickhouse --tail 50", "bigbrotr doctor"])
            + '\n<div class="last-known">' + overview(stale=True) + "</div>")
    out.append(W.Page("home-store-down.html", "/", "Home", down, home=True, json=HOME_JSON, verdict="warn", verdict_reason="LiveLagHigh",
                      store_down=True,
                      as_of_words=f"last data as of {W.at(STALE)}{SEP}ClickHouse does not answer",
                      state="a token holder, ClickHouse down"))
    out.append(W.Page("home-monitor-only.html", "/", "Home",
                      box_head(only="A relay URL or a host name opens its page. Events and authors are not collected: this "
                                    "installation runs only the census.") + "\n" + overview_monitor(), home=True,
                      json=[MONITOR_COUNTS, "/v1/stats/summary"],
                      disabled=W.MONITOR_OFF,
                      state="a token holder, monitor only (census without collect)"))
    out.append(W.Page("home-first-start.html", "/", "Home", box_head() + "\n" + first_day(), home=True, as_of=W.at("2026-12-09 14:20Z"),
                      json=["/v1/status", "/v1/relays/count?by=health"],
                      disabled={"Statistics": "the first day is counted after midnight UTC"},
                      state="a token holder, the first day: no month is complete"))
    return out
