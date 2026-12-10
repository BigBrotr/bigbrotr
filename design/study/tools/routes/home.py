"""Home (`/`): the universal box and the overview of the network as this installation sees it (web.md#home).

Files: index.html (a token holder), home-public.html (an anonymous visitor in public mode), home-first-start.html
(a token holder before the first complete insert day).
"""
import random
from datetime import datetime, timedelta, timezone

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
                                     above="events (M)", below="created_at day (UTC), 2026", tip="events",
                                     col_day="Day", col_value="Events", height=96)},
}
CHARTS["home-events-day-demo"] = dict(CHARTS["home-events-day"], asof=datetime(2026, 12, 9, 0, 45, 3, tzinfo=UTC),
                                     snapshot=True, api="home-events-day")
CHARTS["home-events-day-stale"] = dict(CHARTS["home-events-day"], asof=datetime(2026, 12, 9, 10, 31, 2, tzinfo=UTC),
                                      stale=True, api="home-events-day")
API = {
    "home-events-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                        "SELECT day, sum(n) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                        "GROUP BY day\nORDER BY day;"),
}

KINDS = [(7, "reaction", 23_904_112), (1, "short text note", 15_120_448), (1059, "gift wrap", 3_501_906),
         (6, "repost", 2_204_117), (9735, "zap receipt", 1_480_003)]
CM = S.COVERAGE_MONTH


STALE = "2026-12-09 10:31:02Z"      # the store-down state: the moment of the last values serve read


def overview(operator=True, snapshot=False, stale=False):
    """stale: ClickHouse does not answer; every block shows the last value serve read, with its time (web.md#states)."""
    h = S.HEALTH
    relays = W.block(
        "ov-relays", a("/relays", "Relays"),
        W.figs([("Collected", a("/relays", n(S.COLLECTED)),
                 f"on {n(S.ADDRESSES)} addresses (+{n(S.ADDRESSES_CDN)} CDN)"),
                ("Known", a("/relays?scope=known", n(S.KNOWN)), "discovered, validated, not collected")],
               "Relays in short")
        + W.say(f"Health of the collected relays, from this installation: "
                f"{a('/relays?health=up', W.lens('relay_health', 'up') + ' ' + n(h['up']))}{SEP}"
                f"{a('/relays?health=flaky', W.lens('relay_health', 'flaky') + ' ' + n(h['flaky']))}{SEP}"
                f"{a('/relays?health=down', W.lens('relay_health', 'down') + ' ' + n(h['down']))}{SEP}"
                f"{a('/relays?health=unknown', W.lens('relay_health', 'unknown') + ' ' + n(S.HEALTH_UNKNOWN))}. "
                "A word, not a score: latency never enters it."),
        aside=f"last known at {d('10:31Z')}" if stale else f"as of {d('00:45Z') if snapshot else d('10:42Z')}", span=6,
        source=W.src(["bb.relay"], json="/v1/relays/counts?by=health",
                     sql="SELECT health, count() AS relays\nFROM bb.relay\nGROUP BY health;"))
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
        + W.say(f"{n(CM['partial'])} partly{SEP}{n(CM['refused'])} refused{SEP}{n(CM['paused'])} paused{SEP}"
                f"{n(CM['not_asked'])} not asked. The parts add up to the {n(CM['relays_collected'])} relays collected at any "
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
             .replace(f"complete to {W.day(S.COMPLETE_TO)}</span>", f"complete to {W.day(S.COMPLETE_TO)}{SEP}last known at {d('10:31Z')}</span>")
            for b in out)
    return (f'<section class="overview" aria-labelledby="h-ov">\n<h2 id="h-ov" class="ov-h">The network as this installation sees it</h2>\n'
            + W.grid(relays, events, authors, coverage, per_day)
            + W.cap("Each number links to its page and its JSON. Counts are what this installation saw, among the relays it "
                    "covered.") + "\n</section>")


def overview_monitor():
    """Monitor only: the census runs, collect does not (web.md#states). Relays keep their checks and health; every
    event, author and coverage number says "not collected"."""
    h = S.HEALTH
    gone = ("not collected: this installation runs only the census")
    relays = W.block(
        "ov-relays", a("/relays", "Relays"),
        W.figs([("Checked by the census", a("/relays", n(S.COLLECTED)), f"on {n(S.ADDRESSES)} addresses (+{n(S.ADDRESSES_CDN)} CDN)"),
                ("Known", a("/relays?scope=known", n(S.KNOWN)), "discovered, validated, not checked")], "Relays in short")
        + W.say(f"Health, from the census of this installation: "
                f"{a('/relays?health=up', W.lens('relay_health', 'up') + ' ' + n(h['up']))}{SEP}"
                f"{a('/relays?health=flaky', W.lens('relay_health', 'flaky') + ' ' + n(h['flaky']))}{SEP}"
                f"{a('/relays?health=down', W.lens('relay_health', 'down') + ' ' + n(h['down']))}{SEP}"
                f"{a('/relays?health=unknown', W.lens('relay_health', 'unknown') + ' ' + n(S.HEALTH_UNKNOWN))}."),
        aside=f"as of {d('10:42Z')}", span=6,
        source=W.src(["bb.relay"], json="/v1/relays/counts?by=health",
                     sql="SELECT health, count() AS relays\nFROM bb.relay\nGROUP BY health;"))
    blocks = [relays]
    for bid, head, path, json in (("ov-events", "Events", "/stats/events", "/v1/stats/events?period=month"),
                                  ("ov-authors", "Authors", "/stats/active-authors", "/v1/stats/active-authors?period=month"),
                                  ("ov-coverage", "Coverage", "/coverage", "/v1/coverage?by=month")):
        blocks.append(W.block(bid, a(path, head), W.unknown(gone)
                              + W.say("<code>collection.roles</code> is <code>[\"census\"]</code>. Add <code>collect</code> "
                                      "to the roles to store events; the counts start at its first complete insert day."),
                              span=6, source=W.src([], json=json, words="<code>missing</code>: not collected")))
    return (f'<section class="overview" aria-labelledby="h-ov">\n<h2 id="h-ov" class="ov-h">The network as this installation sees it</h2>\n'
            + W.grid(*blocks)
            + W.cap("This installation measures relays only: it stores no events, so it counts none.") + "\n</section>")


# the four documents the overview is made from (web.md#home)
HOME_JSON = ["/v1/relays/counts?by=health", "/v1/stats/events?period=day", "/v1/stats/events?period=month",
             "/v1/stats/active-authors", "/v1/coverage?by=month"]


def box_head(public=False, snapshot=False):
    return (W.title("Open any event, author or relay")
            + W.ubox(disabled="search needs a running instance" if snapshot else None)
            + ("" if snapshot else '<p class="hint">Takes 64 hex characters, <code>note1</code>, <code>nevent1</code>, <code>naddr1</code>, '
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
                      disabled={"Events": "not in the snapshot: the event list needs a running instance",
                                "Map": "not in the snapshot"}, as_of=W.at("2026-12-09 00:45:03Z"),
                      state="the demo snapshot on the project site (web.md#demo)"))
    down = (box_head() + "\n"
            + W.notice("err", "ClickHouse does not answer",
                       f"Since {W.at('2026-12-09 10:33:40Z')} the engine at <code>http://clickhouse:8123</code> refuses connections. "
                       f"The numbers below are the last values that serve read, at {W.at(STALE)}: they are not current.",
                       f"The status page still answers: it reads PostgreSQL. {a('/status', 'Status')}",
                       ways=["bigbrotr status", "docker compose ps clickhouse"])
            + "\n" + overview(stale=True))
    out.append(W.Page("home-store-down.html", "/", "Home", down, home=True, json=HOME_JSON, verdict="warn", verdict_reason="LiveLagHigh",
                      as_of_words=f"last data as of {W.at(STALE)}{SEP}ClickHouse does not answer",
                      state="a token holder, ClickHouse down"))
    out.append(W.Page("home-monitor-only.html", "/", "Home", box_head() + "\n" + overview_monitor(), home=True, json=HOME_JSON,
                      disabled={"Events": "not collected: this installation runs only the census",
                                "Coverage": "not collected: this installation runs only the census",
                                "Statistics": "not collected: this installation runs only the census"},
                      state="a token holder, monitor only (census without collect)"))
    first = (box_head() + "\n"
             + W.notice("note", "The overview appears after the first complete insert day",
                        f"Expected {W.at('2026-12-10 00:30Z')}: the statistics job closes the day "
                        f"{W.day('2026-12-09')} half an hour after midnight UTC. Until then no number of the network is "
                        "complete, so none is shown.")
             + "\n" + first_start_list())
    out.append(W.Page("home-first-start.html", "/", "Home", first, home=True, as_of=W.at("2026-12-09 10:41:30Z"),
                      disabled={"Coverage": "no history session has ended yet", "Statistics": "the first complete insert day is 2026-12-09",
                                "Map": "the census has not finished its first round"},
                      state="a token holder, before the first complete insert day"))
    return out
