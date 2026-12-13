"""Home (`/`): the universal box and the overview of the network as this installation sees it (web.md#home).

Files: index.html (a token holder), home-public.html (an anonymous visitor in public mode), home-first-start.html
(a token holder before the first complete insert day).
"""
import random
from datetime import datetime, timedelta, timezone

import re

import sample as S
import web as W
from web import C, SEP, a, d, n, q

UTC = timezone.utc


def _days():
    rnd = random.Random(11)
    start = datetime(2026, 11, 9, tzinfo=UTC)
    days = [start + timedelta(days=i) for i in range(30)]
    vals = [int(1_930_000 + rnd.gauss(0, 90_000) + (140_000 if dd.weekday() >= 5 else 0)) for dd in days]
    vals[19] = 2_391_407          # 2026-11-28: a busy day
    return {"days": days, "values": vals}


DAYS = _days()
CHARTS = {
    "home-events-day": {"form": "columns", "src": ["bb.kind_day"], "api": "home-events-day", "asof": S.AS_OF,
                        "data": dict(DAYS, what="Events per created_at day, last 30 days",
                                     above="events (M)", below="`created_at` day (UTC), 2026", tip="events",
                                     col_day="Day", col_value="Events", height=96)},
}
CHARTS["home-events-day-demo"] = dict(CHARTS["home-events-day"], asof=datetime(2026, 12, 9, 0, 45, 3, tzinfo=UTC),
                                     snapshot=True, api="home-events-day")
CHARTS["home-events-day-stale"] = dict(CHARTS["home-events-day"], asof=datetime(2026, 12, 9, 10, 36, 39, tzinfo=UTC),
                                      stale=True, api="home-events-day")
API = {
    "home-events-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                        "SELECT day, sum(n) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                        "GROUP BY day\nORDER BY day;"),
}

KINDS = [(7, "reaction", 23_904_112), (1, "text note", 15_120_448), (1059, "gift wrap", 3_501_906),
         (6, "repost", 2_204_117), (9735, "zap receipt", 1_480_003)]
CM = S.COVERAGE_MONTH


STALE = "2026-12-09 10:36:39Z"      # the store-down state: the as_of_ms of the last answers that serve keeps in memory
# /v1/relays/counts?by=health: the collected relays per health, with their distinct addresses (addresses,
# addresses_cdn) and the total of each scope (scopes: collected, known). bb.relay has no column for "collected": with
# [collect] relays = "discovered" the collected relays are the active ones (data.md#views); the addresses have no view.
HEALTH_SQL = ("-- collected: with [collect] relays = \"discovered\", every active relay\n"
              "SELECT health, count() AS relays\nFROM bb.relay\nWHERE state = 'active' AND url = canonical_url\nGROUP BY health;")


def overview(operator=True, snapshot=False, stale=False):
    """stale: ClickHouse does not answer; every block shows the last value serve read, with its time (web.md#states)."""
    h = S.HEALTH
    relays = W.block(
        "ov-relays", a("/relays", "Relays"),
        W.figs([("Collected", a("/relays", n(S.COLLECTED)),
                 f"on {n(S.ADDRESSES)} addresses (+{n(S.ADDRESSES_CDN)} CDN)"),
                ("Known", a("/relays?scope=known", n(S.KNOWN)), "every relay of the registry, the collected ones included")],
               "Relays in short")
        + W.say(f"Health of the collected relays, from this installation: "
                f"{a('/relays?health=up', W.lens('relay_health', 'up') + ' ' + n(h['up']))}{SEP}"
                f"{a('/relays?health=flaky', W.lens('relay_health', 'flaky') + ' ' + n(h['flaky']))}{SEP}"
                f"{a('/relays?health=down', W.lens('relay_health', 'down') + ' ' + n(h['down']))}{SEP}"
                f"{a('/relays?health=unknown', W.lens('relay_health', 'unknown') + ' ' + n(S.HEALTH_UNKNOWN))}. "
                "A word, not a score: latency never enters it."),
        aside=f"last known at {d('10:36:39Z')}" if stale else f"as of {W.at('2026-12-09 00:45:03Z') if snapshot else W.asof()}", span=6,
        source=W.src(["bb.relay"], json="/v1/relays/counts?by=health", sql=HEALTH_SQL))
    # the snapshot holds no event list: a kind is a plain value there
    kinds = SEP.join(f"kind {d(k) if snapshot else a(f'/events?kinds={k}', d(k))}: {W.big(v)}" for k, nm, v in KINDS[:3])
    events = W.block(
        "ov-events", a("/stats/events", "Events"),
        W.figs([("Stored, created in " + d(S.MONTH), a("/stats/events?period=month&month=2026-11", W.big(CM["events"])),
                 "by <code>created_at</code> month")], "Events in short")
        + W.say(f"{d(S.MONTH)}: {kinds}. {a('/stats/events?period=month&month=2026-11', 'Every kind')}. "
                f"Kinds {d('20000')} to {d('29999')} are not collected by this installation (level <code>skip</code>)."),
        aside=f"complete to {W.day(S.COMPLETE_TO)}", span=6,
        source=W.src(["bb.kind_day"], json="/v1/stats/events?period=month&month=2026-11",
                     sql="SELECT kind, sum(n) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-01' AND day < '2026-12-01'\n"
                         "GROUP BY kind\nORDER BY events DESC;"))
    chart = "home-events-day" + ("-demo" if snapshot else "-stale" if stale else "")
    per_day = W.block("ov-days", a("/stats/events?period=day", "Events per day, last 30 days"), W.chart(chart),
                      aside=f"by <code>created_at</code> day{SEP}complete to {W.day(S.COMPLETE_TO)}")
    authors = W.block(
        "ov-authors", a("/stats/active-authors", "Authors"),
        W.figs([(f"Active in {d(S.MONTH)}", a("/stats/active-authors?period=month&month=2026-11", n(431_877)), "monthly"),
                (f"Active on {W.day(S.DAY)}", a("/stats/active-authors?period=day", n(61_204)), "daily")], "Authors in short")
        + W.say(f"Gift-wrap keys are counted apart: {n(2_940_117)} keys whose every event is a kind {d('1059')} gift wrap. "
                "Each wrap is signed by a fresh random key, so such a key is not a person."),
        aside=f"complete to {W.day(S.COMPLETE_TO)}", span=6,
        source=W.src(["bb.active_authors"], json="/v1/stats/active-authors?period=month&month=2026-11",
                     sql="SELECT period, start, n AS authors\nFROM bb.active_authors\nWHERE start >= '2026-11-01'\nORDER BY period, start;"))
    parts = [("relays_covered", "covered the month", "ok"), ("partial", "partly", "open"),
             ("refused", "refused", "unknown"), ("paused", "paused", "unknown"), ("not_asked", "not asked", "unknown")]
    meter = "".join(f'<i class="{c}" style="flex:{CM[k]} 1 0" title="{w} {CM[k]:,}"></i>' for k, w, c in parts)
    coverage = W.block(
        "ov-coverage", a("/coverage", "Coverage"),
        W.figs([(f"Covered {d(S.MONTH)}", a("/coverage?by=month&month=2026-11", n(CM["relays_covered"])),
                 f"of {n(CM['relays_collected'])} relays collected in the month")], "Coverage in short")
        + f'<div class="meter" role="img" aria-label="Coverage of {S.MONTH}: covered, partly, refused, paused, not asked">{meter}</div>'
        + W.say(f"Solid: covered. Half filled: {n(CM['partial'])} partly. Hatched, not covered: {n(CM['refused'])} refused{SEP}"
                f"{n(CM['paused'])} paused{SEP}{n(CM['not_asked'])} not asked. The parts add up to the {n(CM['relays_collected'])} relays collected at any "
                f"time in {d(S.MONTH)}, more than the {n(S.COLLECTED)} collected today. These are the denominators of "
                "every statistic of the month."),
        aside=f"complete to {W.day(S.COMPLETE_TO)}", span=6,
        source=W.src(["bb.coverage_month"], json="/v1/coverage?by=month&month=2026-11",
                     sql="-- the covered share of each relay; the parts and their rules: bigbrotr coverage --by month\n"
                         "SELECT relay_url, max(covered_s / window_s) AS covered\nFROM bb.coverage_month\n"
                         "WHERE month = 202611\nGROUP BY relay_url;"))
    if stale:                       # every "as of" is the moment of the last read; every aside says it is not current
        out = (relays, events, authors, coverage, per_day)
        relays, events, authors, coverage, per_day = (
            b.replace(f"as of {W.asof()}", f"last known, as of {W.at(STALE)}")
             .replace(f"complete to {W.day(S.COMPLETE_TO)}</span>", f"complete to {W.day(S.COMPLETE_TO)}{SEP}last known at {d('10:36:39Z')}</span>")
            for b in out)
        # a last known number is not a door to a live answer: no number links in this state
        # and every page and document that reads ClickHouse answers 503 now: only the status page stays a link
        relays, events, authors, coverage, per_day = (
            re.sub(r'<a href="(?!/status)[^"]*">(.*?)</a>', r'<span class="muted">\1</span>', b)
            for b in (relays, events, authors, coverage, per_day))
    if snapshot:                    # static files: an address with a query has no file, so it is no link
        relays, events, authors, coverage, per_day = (re.sub(r'<a href="(?!/v1/)[^"?]*\?[^"]*">(.*?)</a>', r"\1", b)
                                                      for b in (relays, events, authors, coverage, per_day))
    cap = ("The numbers are the last values read from ClickHouse; their pages open again when it answers." if stale else
           "Each block head opens its page in this snapshot." if snapshot else
           "Each number links to its page and its JSON.")
    return (f'<section class="overview" aria-labelledby="h-ov">\n<h2 id="h-ov" class="ov-h">The network as this installation sees it</h2>\n'
            + W.grid(relays, events, authors, coverage, per_day)
            + W.cap(cap + " Counts are what this installation saw, among the relays it covered.") + "\n</section>")


MONITOR_COUNTS = "/v1/relays/counts?by=health&scope=known"


def overview_monitor():
    """Monitor only: the census runs, collect does not (web.md#states). Relays keep their checks and health; every
    event, author and coverage number says "not collected"."""
    h = S.HEALTH
    gone = ("not collected: this installation runs only the census")
    # scope collected holds no relay: the block opens on scope known, "checked by the census" (web.md#relay-list)
    relays = W.block(
        "ov-relays", a("/relays?scope=known", "Relays"),
        W.figs([("Known, checked by the census", a("/relays?scope=known", n(S.KNOWN)),
                 f"on {n(S.KNOWN_ADDRESSES)} addresses (+{n(S.KNOWN_ADDRESSES_CDN)} CDN)"),
                ("Active", a("/relays?scope=known&state=active", n(S.COLLECTED)), "checked every 30 min")], "Relays in short")
        + W.say(f"Health, from the census of this installation: "
                f"{a('/relays?scope=known&health=up', W.lens('relay_health', 'up') + ' ' + n(h['up']))}{SEP}"
                f"{a('/relays?scope=known&health=flaky', W.lens('relay_health', 'flaky') + ' ' + n(h['flaky']))}{SEP}"
                f"{a('/relays?scope=known&health=down', W.lens('relay_health', 'down') + ' ' + n(h['down']))}{SEP}"
                f"{a('/relays?scope=known&health=unknown', W.lens('relay_health', 'unknown') + ' ' + n(S.HEALTH_UNKNOWN))}. "
                "Collected: none, collect is off."),
        aside=f"as of {W.asof()}", span=6,
        source=W.src(["bb.relay"], json=MONITOR_COUNTS,
                     sql="SELECT health, count() AS relays\nFROM bb.relay\nWHERE url = canonical_url\nGROUP BY health;"))
    # events, authors and coverage are one block: the same reason holds for all three
    rest = W.block("ov-collect", "Events, authors, coverage",
                   W.say(W.unknown(gone) + ". Every kind is <code>skip</code> in <code>[collect]</code>; a level for "
                         "<code>default</code> or for a kind starts collect. The counts start at its first complete "
                         "insert day."),
                   span=6, source=W.src(["bb.kind_day"], json="/v1/stats/events?period=month", words="<code>missing</code>: not collected",
                                         sql="SELECT count() AS days\nFROM bb.kind_day;\n-- 0: no event is collected"))
    blocks = [relays, rest]
    return (f'<section class="overview" aria-labelledby="h-ov">\n<h2 id="h-ov" class="ov-h">The network as this installation sees it</h2>\n'
            + W.grid(*blocks)
            + W.cap("This installation measures relays only: it stores no events, so it counts none.") + "\n</section>")


# the four documents the overview is made from (web.md#home)
HOME_JSON = ["/v1/relays/counts?by=health", "/v1/stats/events?period=day", "/v1/stats/events?period=month",
             "/v1/stats/active-authors", "/v1/coverage?by=month"]


def box_head(public=False, snapshot=False, only=None, off=None):
    """only: what the box can still open in this state, said under it (no collect). off: why the box opens nothing."""
    return (W.title("Open any event, author or relay")
            + W.ubox(disabled="Search needs a running installation" if snapshot else off)
            + (f'<p class="hint">{only}</p>' if only else "")
            + ("" if snapshot or only or off else '<p class="hint">Takes 64 hex characters, <code>note1</code>, <code>nevent1</code>, <code>naddr1</code>, '
              '<code>kind:pubkey:d</code>, <code>npub1</code>, <code>nprofile1</code>, a <code>wss://</code> URL or a host '
              'name. Never paste a secret key: <code>nsec1</code> is refused and not stored.</p>'))


def first_start_list():
    """The first-start list of the status page, in place of the overview, for a token holder (web.md#status)."""
    from routes import status
    return status.first_start_block(on_home=True)


def pages():
    out = [
        W.Page("index.html", "/", "Home", box_head() + "\n" + overview(), home=True, json=HOME_JSON,
               state="a token holder"),
        W.Page("home-public.html", "/", "Home", box_head(True) + "\n" + overview(False), home=True, operator=False, json=HOME_JSON,
               public=True, state="an anonymous visitor, public mode"),
    ]
    out.append(W.Page("home-demo.html", "/", "Home", box_head(snapshot=True) + "\n" + overview(False, True), home=True,
                      operator=False, snapshot="2026-12-09",
                      disabled={"Events": "not in the snapshot: the event list needs a running installation",
                                "Map": "not in the snapshot"}, as_of=W.at("2026-12-09 00:45:03Z"),
                      state="the demo snapshot on the project site (web.md#demo)"))
    down = (box_head(off="Opens nothing while ClickHouse does not answer: every page it would open answers 503") + "\n"
            + W.notice("warn", "ClickHouse does not answer",
                       f"Since {W.at('2026-12-09 10:36:41Z')} ClickHouse refuses connections. "
                       f"Every page that reads ClickHouse answers {d(503)} <code>store-unavailable</code>. The numbers "
                       f"below are the last answers that serve keeps in memory, as of {W.at(STALE)}: they are not current.",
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
                      json=[MONITOR_COUNTS, "/v1/stats/events?period=month"],
                      disabled=W.MONITOR_OFF,
                      state="a token holder, monitor only (census without collect)"))
    first = (box_head() + "\n"
             + W.notice("note", "The overview appears after the first complete insert day",
                        f"Expected {W.at('2026-12-10 00:30Z')}: the statistics job closes the day "
                        f"{W.day('2026-12-09')} half an hour after midnight UTC. Until then no number of the network is "
                        "complete, so none is shown.")
             + "\n" + first_start_list())
    out.append(W.Page("home-first-start.html", "/", "Home", first, home=True, as_of='<span class="words">—</span>',
                      disabled={"Events": "no event is stored yet", "Coverage": "no history session has ended yet", "Statistics": "the first complete insert day is 2026-12-09",
                                "Map": "the census has not finished its first round"},
                      state="a token holder, before the first complete insert day"))
    return out
