"""The headline numbers over time (`/stats/summary`, web.md#stats-summary): one row per headline number of the home, one
column per month. Each month has two values: the first one that the headline log has for it (the first cut after the
month ended) and the value at the current cut. A number quoted in March can so be read again in June, also for the
tables that keep only their last state.

It reads the headline log (`bb.headline_log`, statistics plan q-108) through `/v1/stats/summary`: fields provisional.

File: stats-summary.html.
"""
import sample as S
import web as W
from routes import home as H
from routes import stats as ST
from web import C, SEP, a, d, n, q

MONTHS = ["2026-06", "2026-07", "2026-08", "2026-09", "2026-10", "2026-11"]
JSON = "/v1/stats/summary?since=2026-06&until=2026-11"
CLI = "summary --since 2026-06 --until 2026-11"
# the share of the value of today that the first cut after the month ended already held: history brings the rest
FIRST = {"2026-06": 0.941, "2026-07": 0.948, "2026-08": 0.953, "2026-09": 0.957, "2026-10": 0.962}
EVENTS_FIRST = {m: round(S.EVENTS_MONTH[m] * f) for m, f in FIRST.items()} | {S.MONTH: ST.EVENTS_THEN[S.MONTH]}
KEYS_FIRST = {m: round(ST.AUTHORS[m] * (1 - (1 - f) / 3)) for m, f in FIRST.items()} | {S.MONTH: 428_904}
# relays with an answered round on the last census day of the month: a fact of one day, the same at every cut
ANSWERED = {"2026-06": 1_262, "2026-07": 1_270, "2026-08": 1_279, "2026-09": 1_284, "2026-10": 1_291, "2026-11": 1_296}
# the median bucket of the relays seen holding a note (kind 1): history adds holders to an older month
MEDIAN = {m: ("3 to 5", "2" if m in ("2026-06", "2026-11") else "3 to 5") for m in MONTHS}
GONE = dict(zip(H.MONTHS13, H.GONE13))
GONE_FIRST = {"2026-06": 0.0009, "2026-07": 0.0011, "2026-08": 0.0008, "2026-09": 0.0012, "2026-10": 0.0009, "2026-11": 0.0010}
ANSWERED13 = [None, None, 1_204, 1_211, None, 1_238, 1_251] + [ANSWERED[m] for m in MONTHS]
CHARTS = {"summary-spark-answered": {"form": "spark", "data": ANSWERED13}}

MEANING = ("Each headline number of the home, month by month: the first value that this installation logged for the "
           "month, and its value at the current cut.")
HOW = [
    "After the statistics of an insert day are complete, the installation writes the headline numbers of that cut into "
    "a log. The log is a record: it is never built again, so it keeps what the home showed.",
    "First: the value at the first cut after the month ended. Now: the value at the current cut. The difference is "
    "what arrived later, mostly events that history sessions brought. A number of one census day has one value: a "
    "later cut does not change it.",
    "A month is the month of <code>created_at</code>. Each value keeps the coverage of its month; a month with low "
    "coverage says so beside the number.",
    "The tables behind the keys and the median keep only their last state: for a past month the log is the only place "
    "that holds the value that was shown.",
    ST.OTHER_HERE,
]


def cell(now, first=None):
    """The value at the current cut; under it the first value that the log has for the month, when it differs."""
    if first is None or first == now:
        return now
    return f'{now}<span class="under">first {first}</span>'


def pct4(v):
    """A share given in percent with four decimals, as the log holds it: 0.0011 %."""
    return q(f"{v:.4f}", "%")


def rows():
    def name(words, path, spark, period):
        return (a(path, words) + f'<span class="under">{period}</span>', W.chart(spark) if spark else "")
    out = []
    ev = name("Events seen", "/stats/events", "stats-spark-events", "in the month")
    out.append([*ev, *[cell(n(S.EVENTS_MONTH[m]), n(EVENTS_FIRST[m])) for m in MONTHS]])
    keys = name("Keys that signed an event", "/stats/authors", "stats-spark-keys", "in the month")
    out.append([*keys, *[cell(n(ST.AUTHORS[m]), n(KEYS_FIRST[m])) for m in MONTHS]])
    up = name("Relays that answered", "/stats/relay-census", "summary-spark-answered", "on the last day of the month")
    out.append([*up, *[cell(n(ANSWERED[m])) for m in MONTHS]])
    med = name("Relays seen holding a note", "/stats/replication", None, "the median, kind 1")
    out.append([*med, *[cell(ST.rng(MEDIAN[m][0]), ST.rng(MEDIAN[m][1])) for m in MONTHS]])
    live = name("First live arrival of a note", "/stats/delay", None, "for half of the notes")
    out.append([*live, *[cell(f'<span class="unit">under&nbsp;</span>{q(2, "s")}') for m in MONTHS]])
    gone = name("Gone with no cause", "/stats/gone", "stats-spark-gone", "of the ids asked again")
    out.append([*gone, *[cell(pct4(GONE[m]), pct4(GONE_FIRST[m])) for m in MONTHS]])
    return out


def table_block():
    cols = [C("Headline number", "key", cls="w"), C("13 months", "val", cls="spark")] + [C(d(m), "num") for m in MONTHS]
    return W.block(
        "months", "Month by month",
        W.say("In each cell: the value at the current cut. Under it, when it differs: the first value that the log "
              "has for the month, at the first cut after the month ended.")
        + W.table(cols, rows(), form="compare", dense=True, extra_cls="hl")
        + W.cap(f"A name leads to the page of its question. No month of {d(MONTHS[0])} to {d(MONTHS[-1])} has low "
                "coverage."),
        aside=f"by <code>created_at</code> month{SEP}{d(MONTHS[0])} to {d(MONTHS[-1])}", span=12,
        source=W.src(["bb.headline_log"], json=JSON,
                     sql="SELECT name, start, insert_day, value, relays_covered, relays_collected, low_coverage\n"
                         "FROM bb.headline_log\nWHERE start >= '2026-06-01' AND start < '2026-12-01'\n"
                         "ORDER BY name, start, insert_day;"))


def page():
    form = ST.change_block("/stats/summary", [W.field("since", "From month", value="2026-06"), W.field("until", "To month", value="2026-11")],
                           ST.periods("/stats/summary", [("6 months", "since=2026-06&until=2026-11", True),
                                                         ("12 months", "since=2025-12&until=2026-11", False), ("all", "", False)]),
                           note="No <code>as_of</code>: the log is the history of the cuts.", span=12)
    cut = S.CITE_CUT
    use = W.use_numbers(f"bigbrotr {W.VERSION_MARK} · summary 2026-06..2026-11 · {cut} · denominator none · bigbrotr stats {CLI}",
                        link="/stats/summary?since=2026-06&until=2026-11",
                        link_note="the first values never change; the values now are those of the day the link is opened",
                        json=JSON, csv=JSON + "&format=csv",
                        sql="SELECT name, start, insert_day, value\nFROM bb.headline_log\n"
                            "WHERE start >= '2026-06-01' AND start < '2026-12-01'\nORDER BY name, start, insert_day;",
                        cli=f"bigbrotr stats {CLI}")
    return ST.qpage("stats-summary.html", "/stats/summary", "The headline numbers over time", "size", json=JSON,
                    cli=f"bigbrotr stats {CLI}", facts=["the six numbers of the home", f"{d(MONTHS[0])} to {d(MONTHS[-1])}"],
                    answer_=W.provisional("q-108"), meaning_=MEANING, main=[table_block(), form], how=HOW, use_=use,
                    related_=[("How many events were seen?", "/stats/events"), ("How many keys signed an event?", "/stats/authors"),
                              ("On how many relays was each event seen?", "/stats/replication")],
                    description=(f"The six headline numbers of the home for each month, {MONTHS[0]} to {MONTHS[-1]}: the first "
                                 f"value logged and the value now. Data to {S.COMPLETE_TO}."))


def pages():
    return [page()]
