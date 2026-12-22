"""Home (`/`): what this is, how big and how alive the network is as this installation sees it, what changed,
and where to go (web.md#home).

The first screen, in order: the title, the box, the tiles of the last complete month (each with its change and a
small series), one line for yesterday, one line for the coverage of the month with its meter, "What changed", the
entry points. Under it: events per day of the last 30 days, and the events of the month by family. Every value is
a field of one document; the page computes nothing.

Files: home-public.html (an anonymous reader, public mode), index.html (a token holder), home-low-coverage.html (the
month is flagged low coverage), home-no-summary.html (a release before the summary document), home-demo.html (the demo snapshot), home-store-down.html (ClickHouse does not
answer), home-monitor-only.html (the census without collect), home-first-start.html (before the first complete
insert day).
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
    vals[-1] = S.EVENTS_DAY       # 2026-12-08: the line "yesterday" has the same count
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
                        "data": dict(DAYS, what="Events per created_at day, last 30 days",
                                     above="events (M)", below="`created_at` day (UTC), 2026", tip="events",
                                     col_day="Day", col_value="Events", height=96)},
    "home-spark-events": {"form": "spark", "data": EVENTS13},
    "home-spark-keys": {"form": "spark", "data": KEYS13},
    "home-spark-up": {"form": "spark", "data": UP30},
    "home-spark-gone": {"form": "spark", "data": GONE13},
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

# the events of the month by family of kinds (the kind registry): name, a kind of the family, events, change on PREV
FAMILIES = [("Reactions", 7, 23_904_112, 0.031), ("Notes", 1, 15_120_448, 0.051), ("Profiles and lists", 0, 5_098_300, 0.012),
            ("Gift wraps", 1059, 3_501_906, -0.011), ("Reposts", 6, 2_204_117, 0.024), ("Zaps", 9735, 1_480_003, 0.067)]
OTHERS = S.COVERAGE_MONTH["events"] - sum(f[2] for f in FAMILIES)
CM = S.COVERAGE_MONTH
# the month when the document flags it low coverage (home-low-coverage.html): the five parts add up to the same relays
CM_LOW = dict(CM, relays_covered=1_094, partial=180, refused=52, paused=12, not_asked=144, weighted_ratio=0.74, low_coverage=True)
assert sum(CM_LOW[k] for k in ("relays_covered", "partial", "refused", "paused", "not_asked")) == CM_LOW["relays_collected"]

STALE = "2026-12-09 10:36:39Z"      # the store-down state: the as_of_ms of the last answers that serve keeps in memory
# the documents the home is made from: the summary (the headline numbers and what changed), the relay counts, the
# coverage of the month, the events per day
HOME_JSON = ["/v1/stats/summary", "/v1/relays/counts?by=health", "/v1/coverage?by=month&month=2026-11",
             "/v1/stats/events?period=day"]
COVERAGE_SQL = ("SELECT relays_collected, relays_covered, partial, refused, paused, not_asked\n"
                "FROM bb.coverage_month\nWHERE month = '2026-11-01' AND kind IS NULL;")
MONITOR_COUNTS = "/v1/relays/counts?by=health&scope=known"
TITLE = "The Nostr network as this installation sees it"


def box_head(snapshot=False, only=None, off=None):
    """The title of the page and the box with its own label. only: what the box can still open in this state, said
    under it (no collect). off: why the box opens nothing."""
    hint = only or ("" if snapshot or off else "Never paste a secret key (<code>nsec</code>).")
    return (W.title(TITLE)
            + W.ubox(disabled="Search needs a running installation." if snapshot else off,
                     label="Open an event, an author, a relay or a kind")
            + (f'<p class="hint">{hint}</p>' if hint else ""))


def health_words(scope=""):
    h = S.HEALTH
    return SEP.join(a(f"/relays?{scope}health={k}", W.lens("relay_health", k) + " " + n(h[k])) for k in ("flaky", "down"))


def tile_relays(monitor=False):
    return dict(label="Relays up, now", num=a("/relays?scope=known&health=up" if monitor else "/relays?health=up", n(S.HEALTH["up"])),
                spark="home-spark-up",
                lines=[f"of {n(S.COLLECTED)} active relays that the census checks" if monitor else
                       f"of {n(S.COLLECTED)} collected on {n(S.ADDRESSES)} addresses and {n(S.ADDRESSES_CDN)} CDN addresses",
                       health_words("scope=known&" if monitor else "")])


def tiles(low=False, summary=True):
    """The six headline numbers, the last complete month. low: the document flags the month low coverage: the words
    stand beside the value of tiles 1, 2 and 4, and no change is printed across the month. summary False: the summary
    document does not exist in this release (the route answers 404): tiles 1 to 3 keep their values, which read
    documents that exist; no change, no small series, and the tiles of a later document are not drawn."""
    m, prev = d(S.MONTH), d(PREV)
    flag = a("/coverage", "low coverage") if low else None
    ch_events = f"{prev}: {W.big(EVENTS_PREV)}" if low else W.change(CM["events"] / EVENTS_PREV - 1, prev, W.big(EVENTS_PREV))
    ch_keys = f"{prev}: {n(KEYS_PREV)}" if low else W.change(S.ACTIVE_MONTH / KEYS_PREV - 1, prev, n(KEYS_PREV))
    events = dict(label=f"Events seen, {m}", num=a("/stats/events?period=month&month=2026-11", W.big(CM["events"])), flag=flag,
                  spark="home-spark-events", lines=[ch_events, f"{n(S.EVENTS_DAY)} on {W.day(S.DAY)}"])
    keys = dict(label=f"Keys that signed an event, {m}", num=a("/stats/authors?period=month&month=2026-11", n(S.ACTIVE_MONTH)), flag=flag,
                spark="home-spark-keys", lines=[ch_keys, f"{n(212_400)} wrote a note{SEP}{n(38_100)} new"])
    if not summary:
        events = dict(events, spark=None, lines=[f"{n(S.EVENTS_DAY)} on {W.day(S.DAY)}"])
        keys = dict(keys, spark=None, lines=[f"{n(S.ACTIVE_DAY)} on {W.day(S.DAY)}"])
        return W.tiles([events, keys, dict(tile_relays(), spark=None)])
    return W.provisional("q-108", "q-110", "q-111", "q-112", "q-118", "q-120") + W.tiles([
        events, keys, tile_relays(),
        dict(label=f"Relays seen holding a note, {m}",
             num=a("/stats/replication?month=2026-11&kinds=1", f'{d(3)}<span class="unit">&nbsp;to&nbsp;</span>{d(5)}'), flag=flag,
             lines=[f"median{SEP}{W.pct(0.306)} of notes on one relay only",
                    f"{n(5)} relays were seen holding half of all events, {n(41)} holding {W.pct(0.9, 0)}"]),
        dict(label=f"First live arrival of a note, {m}",
             num=a("/stats/delay?month=2026-11&kinds=1", f'<span class="unit">under&nbsp;</span>{q(2, "s")}'),
             lines=[f"for half of the notes{SEP}{W.pct(0.95, 0)} within {q(64, 's')}", f"of {n(14_204_118)} notes with a live arrival"]),
        dict(label=f"Gone with no cause, {m}", num=a("/stats/gone?month=2026-11", W.pct(0.000011)),
             spark="home-spark-gone",
             lines=[f"{n(3_410)} of {n(310_204_118)} ids asked again", f"on {n(1_204)} relays audited"]),
    ])


# the tables and views of the statistics plan that the tiles read through the summary document
SUMMARY_VIEWS = ("bb.headline_log", "bb.replication_summary", "bb.relay_cover", "bb.delay_summary", "bb.gone_month")


def lines(cm=CM, low=False, summary=True):
    """One line for the last complete day and one for the coverage of the month, with its meter beside it and its
    key in one line (the words of the coverage resource)."""
    parts = [("relays_covered", "covered", "ok"), ("partial", "partly", "open"),
             ("refused", "refused", "unknown"), ("paused", "paused", "unknown"), ("not_asked", "not asked", "unknown")]
    meter = W.meter([(cm[k], c, f"{w} {cm[k]:,}") for k, w, c in parts],
                    f"Coverage of {S.MONTH}: covered, partly, refused, paused, not asked")
    key = SEP.join(f"{w} {n(cm[k])}" for k, w, c in parts)
    flag = f'{SEP}{a("/coverage", "low coverage")}' if low else ""
    return ('<div class="home-lines">'
            + W.say(f"{W.day(S.DAY)}: {n(S.EVENTS_DAY)} events{SEP}{n(S.ACTIVE_DAY)} keys signed an event")
            + '<div class="cov">'
            + W.say(f'{a("/coverage", "Coverage")} of {d(S.MONTH)}: {n(cm["relays_covered"])} of {n(cm["relays_collected"])} '
                    f"collected relays covered the month{flag}")
            + meter + "</div>" + W.cap(f"{key}{SEP}complete to {W.day(S.COMPLETE_TO)}")
            + W.src(["bb.kind_day", "bb.relay", "bb.coverage_month"] + (list(SUMMARY_VIEWS) if summary else []),
                    json="/v1/stats/summary" if summary else "/v1/coverage?by=month&month=2026-11", sql=COVERAGE_SQL)
            + "</div>")


def changed(monitor=False):
    """What changed: at most five lines, each one sentence with its two values and one link."""
    since = W.day("2026-12-01")
    down = (f'{W.relay("wss://nostr.oxtr.dev")} has not answered for {q(3, "d")}'
            + ("" if monitor else f' (it held {W.pct(S.ROW["wss://nostr.oxtr.dev"]["events_30d"] / CM["events"])} of the events of {d(S.MONTH)})'))
    items = [down]
    if not monitor:
        items += [f'{a("/kinds/30023", "Long-form articles")} (NIP-23): {n(41_200)} in {d(S.MONTH)}, '
                  + W.change(41_200 / 29_900 - 1, d(PREV), n(29_900)),
                  f'{d(PREV)} {a("/stats/summary", "now counts")} {W.big(EVENTS_PREV)} events, '
                  f'{W.pct(EVENTS_PREV / EVENTS_PREV_WEEK_AGO - 1)} more than a week ago ({W.big(EVENTS_PREV_WEEK_AGO)})']
    body = '<ul class="changes">' + "".join(f"<li>{x}</li>" for x in items) + "</ul>"
    return W.provisional("q-108") + W.block("ov-changed", f"What changed since {since}", body,
                   aside=f'a line stands here when a change passes its <a href="{W.doc("statistics#thresholds")}">threshold</a>',
                   source=W.src(["bb.kind_day", "bb.relay"], json="/v1/stats/summary",
                                sql="SELECT month, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-10-01' AND day < '2026-12-01'\n"
                                    "GROUP BY toYYYYMM(day) AS month\nORDER BY month;"))


def entry_points():
    return W.entries([("Relays", "find and compare", "/relays"), ("Statistics", f"{d(S.STATS_INDEX[0])} questions in {d(S.STATS_INDEX[1])} themes", "/stats"),
                      ("Coverage", "what was asked, and what was not", "/coverage"), ("About and method", "", "/about")])


def families():
    total = CM["events"]
    rows = [(a(f"/kinds?family={nm.lower().replace(' ', '-')}", nm), W.big(v), v / total, W.change(ch))
            for nm, k, v, ch in FAMILIES]
    body = W.provisional("q-109") + W.ranked(("Family", "Events", f"Change on {d(PREV)}"), rows, rest=("others", W.big(OTHERS), OTHERS / total, ""))
    return W.block("ov-families", f"Events of {d(S.MONTH)} by family", body,
                   aside=f"by <code>created_at</code>{SEP}complete to {W.day(S.COMPLETE_TO)}", span=6,
                   source=W.src(["bb.kind_day"], json="/v1/stats/events?period=month&month=2026-11&group=family",
                                sql="SELECT kind, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-01' AND day < '2026-12-01'\n"
                                    "GROUP BY kind\nORDER BY events DESC;\n-- the family of each kind: GET /v1/kinds"))


def per_day(snapshot=False, stale=False, span=6):
    chart = "home-events-day" + ("-demo" if snapshot else "-stale" if stale else "")
    return W.block("ov-days", a("/stats/events?period=day", "Events per day, last 30 days"), W.chart(chart),
                   aside=f"by <code>created_at</code> day{SEP}complete to {W.day(S.COMPLETE_TO)}", span=span)


def overview(snapshot=False, stale=False, low=False, summary=True):
    """The home under the box. stale: ClickHouse does not answer; every number is the last value that serve read,
    and no number links to a page that would answer 503 (web.md#states). snapshot: static files, so an address
    with a query is no link. summary False: a release before the summary document: the tiles, the lines and the
    chart that read documents that exist; no change, no series, no "What changed", no families."""
    first = tiles(low, summary) + lines(CM_LOW if low else CM, low, summary) + "\n" + (changed() + "\n" if summary else "")
    rest = ('<div class="home-more">' + entry_points()
            + W.grid(per_day(snapshot, stale, span=6 if summary else 12), families() if summary else "") + "</div>")
    body = first + rest
    if stale:
        body = (body.replace(f"as of {W.asof()}", f"last known, as of {W.at(STALE)}")
                    .replace(f"complete to {W.day(S.COMPLETE_TO)}", f"complete to {W.day(S.COMPLETE_TO)}{SEP}last known at {d('10:36:39Z')}"))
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
            + "\n" + changed(monitor=True) + "\n" + entry_points())


def first_start_list():
    """The first-start list of the status page, in place of the overview, for a token holder (web.md#status)."""
    from routes import status
    return status.first_start_block(on_home=True)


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
    out.append(W.Page("home-no-summary.html", "/", "Home", box_head() + "\n" + overview(summary=False), home=True, operator=False,
                      json=["/v1/relays/counts?by=health", "/v1/stats/events?period=month", "/v1/stats/authors?period=month",
                            "/v1/coverage?by=month&month=2026-11"], public=True,
                      state="a release before the summary document: tiles 1 to 3 with their values, no change, no series, "
                            "no \"What changed\"", **share))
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
    first = (box_head() + "\n"
             + W.notice("note", "The overview appears after the first complete insert day",
                        f"Expected {W.at('2026-12-10 00:30Z')}: the statistics job closes the day "
                        f"{W.day('2026-12-09')} half an hour after midnight UTC. Until then no number of the network is "
                        "complete, so none is shown.")
             + "\n" + first_start_list())
    out.append(W.Page("home-first-start.html", "/", "Home", first, home=True, as_of_words="no data yet",
                      disabled={"Events": "no event is stored yet", "Coverage": "no history session has ended yet",
                                "Statistics": "the first complete insert day is 2026-12-09"},
                      state="a token holder, before the first complete insert day"))
    return out
