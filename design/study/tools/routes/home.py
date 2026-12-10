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
API = {
    "home-events-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                        "SELECT day, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                        "GROUP BY day\nORDER BY day;"),
}

KINDS = [(7, "reaction", 23_904_112), (1, "short text note", 15_120_448), (1059, "gift wrap", 3_501_906),
         (6, "repost", 2_204_117), (9735, "zap receipt", 1_480_003)]
CM = S.COVERAGE_MONTH


def overview(operator=True, snapshot=False):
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
        aside=f"as of {d('23:59Z') if snapshot else d('10:42Z')}", span=6,
        source=W.src(["bb.relay"], json="/v1/relays/counts?by=health",
                     sql="SELECT health, count() AS relays\nFROM bb.relay\nWHERE state = 'active'\nGROUP BY health;"))
    # the snapshot holds no event list: a kind is a plain value there
    kinds = SEP.join(f"{d(k) if snapshot else a(f'/events?kinds={k}', d(k))} {W.big(v)}" for k, nm, v in KINDS[:3])
    events = W.block(
        "ov-events", a("/stats/events", "Events"),
        W.figs([("Stored, created in " + d(S.MONTH), a("/stats/events?period=month&month=2026-11", W.big(CM["events"])),
                 "by <code>created_at</code> month")], "Events in short")
        + W.say(f"{d(S.MONTH)} by kind: {kinds}. {a('/stats/events?period=month&month=2026-11', 'Every kind')}. "
                "A kind that this installation does not collect is not in the counts."),
        aside=f"complete to {W.day(S.COMPLETE_TO)}", span=6,
        source=W.src(["bb.kind_day"], json="/v1/stats/events?period=month&month=2026-11",
                     sql="SELECT kind, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-01' AND day < '2026-12-01'\n"
                         "GROUP BY kind\nORDER BY events DESC;"))
    per_day = W.block("ov-days", a("/stats/events?period=day", "Events per day, last 30 days"), W.chart("home-events-day"),
                      aside=f"by <code>created_at</code> day{SEP}complete to {W.day(S.COMPLETE_TO)}")
    authors = W.block(
        "ov-authors", a("/stats/active-authors", "Authors"),
        W.figs([(f"Active in {d(S.MONTH)}", a("/stats/active-authors?period=month&month=2026-11", n(431_877)), "monthly"),
                (f"Active on {W.day(S.DAY)}", a("/stats/active-authors?period=day", n(61_204)), "daily")], "Authors in short")
        + W.say(f"Gift-wrap keys are counted apart: {n(2_940_117)} keys whose every event is a kind {d('1059')} gift wrap. "
                "Each wrap is signed by a fresh random key, so such a key is not a person."),
        aside=f"complete to {W.day(S.COMPLETE_TO)}", span=6,
        source=W.src(["bb.active_authors"], json="/v1/stats/active-authors?period=month&month=2026-11",
                     sql="SELECT period, start, authors\nFROM bb.active_authors\nWHERE start >= '2026-11-01'\nORDER BY period, start;"))
    parts = [("relays_covered", "covered the month", "ok"), ("partial", "partly", "warn"),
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
                     sql="SELECT month, relays_collected, relays_covered, partial, refused, paused, not_asked\n"
                         "FROM bb.coverage_month\nWHERE month = '2026-11';"))
    return (f'<section class="overview" aria-labelledby="h-ov">\n<h2 id="h-ov" class="ov-h">The network as this installation sees it</h2>\n'
            + W.grid(relays, events, authors, coverage, per_day)
            + W.cap("Each number links to its page and its JSON. Counts are what this installation saw, among the relays it "
                    "covered.") + "\n</section>")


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
        W.Page("index.html", "/", "Home", box_head() + "\n" + overview(), home=True, json=None,
               cli="bigbrotr status", state="a token holder"),
        W.Page("home-public.html", "/", "Home", box_head(True) + "\n" + overview(False), home=True, operator=False,
               public=True, state="an anonymous visitor, public mode"),
    ]
    out.append(W.Page("home-demo.html", "/", "Home", box_head(snapshot=True) + "\n" + overview(False, True), home=True,
                      operator=False, snapshot=S.COMPLETE_TO,
                      disabled={"Events": "not in the snapshot: the event list needs a running instance",
                                "Map": "not in the snapshot"}, as_of=W.at("2026-12-08 23:59:58 UTC"),
                      state="the demo snapshot on the project site (web.md#demo)"))
    first = (box_head() + "\n"
             + W.notice("note", "The overview appears after the first complete insert day",
                        f"Expected {W.at('2026-12-10 00:30Z')}: the statistics job closes the day "
                        f"{W.day('2026-12-09')} half an hour after midnight UTC. Until then no number of the network is "
                        "complete, so none is shown.")
             + "\n" + first_start_list())
    out.append(W.Page("home-first-start.html", "/", "Home", first, home=True, as_of=W.at("2026-12-09 10:41:30 UTC"),
                      disabled={"Coverage": "no history session has ended yet", "Statistics": "the first complete insert day is 2026-12-09",
                                "Map": "the census has not finished its first round"},
                      state="a token holder, before the first complete insert day"))
    return out
