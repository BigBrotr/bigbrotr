"""Statistics (`/stats`, `/stats/{question}`): one page per question of api.md#res-stats, each a chart with its
table, its denominator, "complete to" and "cite this" (web.md#stats).

Files: stats.html (the questions), stats-events.html, stats-replication.html, stats-active-authors.html,
stats-deletions.html, stats-overlap.html, stats-delay.html; the states (web.md#states): stats-events-behind.html
(statistics behind), stats-delay-provenance.html (provenance off, then on), stats-replication-list.html (a relay
list in place of the registry), stats-replication-rebuilding.html (a table that is being rebuilt),
stats-monitor-only.html (monitor only), stats-first-start.html (no complete insert day yet).
"""
from datetime import date, datetime, timezone

import sample as S
import web as W
from routes import home as H
from web import C, SEP, a, d, esc, n, q

UTC = timezone.utc
CM = S.COVERAGE_MONTH
COV = {m: (collected, covered, weighted) for m, collected, covered, weighted in S.COVERAGE_MONTHS}
MONTHS = [m for m, *_ in S.COVERAGE_MONTHS]          # 2025-12 … 2026-12 (the month so far)
FULL = MONTHS[:-1]                                    # the complete months
DEC_SO_FAR = sum(v for day, v in zip(H.DAYS["days"], H.DAYS["values"]) if day.month == 12)
LAST_DAY = H.DAYS["values"][-1]                       # events created on S.DAY


# ---------------------------------------------------------------- parts that every statistics page has
def head(words, json, *facts, back=True):
    """The title line: the question in words; under it the way back, "complete to" and the short facts."""
    return W.title(words, json=json, sub=([a("/stats", "Statistics")] if back else [])
                   + [f"complete to {W.day(S.COMPLETE_TO)}", *facts])


def select(name, label, options, current):
    """A closed choice of the form: radio buttons (the system has no dropdown); the name is the parameter of the API,
    the values the words of the API."""
    radios = "".join(f'<label class="opt"><input type="radio" name="{esc(name)}" value="{esc(o)}"'
                     f'{" checked" if o == current else ""}> <code>{esc(o)}</code></label>' for o in options)
    return f'<fieldset class="f order"><legend>{label} (<code>{esc(name)}</code>)</legend>{radios}</fieldset>'


def tbl(cols, rows, cap=None, **kw):
    """A table of things and its caption under it: a list-form table keeps its caption at the width of the block."""
    return W.table(cols, rows, **kw) + (W.cap(cap) if cap else "")


def qform(action, fields, note=""):
    """The form of a question: GET, every field a parameter of the API; the button is the last cell, a note under it.
    A label ends where the name of the parameter completes it ("Only these" `kinds`), so no word comes twice."""
    return ('<div class="qform">' + W.form(action, fields, "Show") + (f'<p class="hint">{note}</p>' if note else "")
            + "</div>")


def as_of_field(value="", hint=None, complete=S.COMPLETE_TO):
    return W.field("as_of", "Counted to insert day", value=value, placeholder="YYYY-MM-DD",
                   hint=hint or f"the numbers as they were then; empty: {d(complete)}")


def cite(question, filt, denom, cmd, as_of=True, config=None, cut_to=None):
    """The cite string of the document (api.md#cut), printed unchanged. The denominator slot follows the table of
    api.md#cut. A question kept only in its last state refuses as_of (api.md#cut): its command has none."""
    cut = S.CITE_CUT.replace("config 3c1f9a02e7d4", f"config {config}") if config else S.CITE_CUT
    to = cut_to or S.COMPLETE_TO
    cut = cut.replace(f"cut ins ≤ {S.COMPLETE_TO}", f"cut ins ≤ {to}")
    return W.cite(f"bigbrotr {W.VERSION_MARK} · {question} {filt} · {cut} · {denom} · bigbrotr stats {cmd}"
                  + (f" --as-of {to}" if as_of else ""))


def covered_slot(month, cov=None):
    """The denominator slot of events and active-authors: the kind-less coverage of the last month of the answer."""
    collected, covered, _ = (cov or COV)[month]
    return f"relays covered {covered:,} of {collected:,}"


def covered_words(month, kind=None, covered=None, weighted=None):
    """The denominator of a month, in the words of web.md#stats."""
    collected, cov, w = COV[month]
    cov, weighted = covered or cov, weighted or w
    k = f' for <span class="nowrap">kind {d(kind)}</span>' if kind is not None else ""
    return f"{n(cov)} of {n(collected)} collected relays covered {d(month)}{k}, {W.pct(weighted)} weighted by events"


def low_words(months, cov=None):
    cov = cov or COV
    parts = [f"{d(m)} ({n(cov[m][1])} of {n(cov[m][0])}, {W.pct(cov[m][2])} weighted)" for m in months]
    return ("Low coverage, drawn hatched: " + " and ".join(parts) + ". The number is shown; it counts less of the "
            "network.")


def month_rows(values, tip_open=None):
    """The rows of a chart of months: the low months hatched, the month so far outlined."""
    rows = []
    for m in FULL:
        low = S.low_coverage(m)
        rows.append((m, values[m], "low" if low else None, "low coverage" if low else None))
    if tip_open is not None:
        rows.append(("2026-12", tip_open, "open", f"so far, to {S.COMPLETE_TO}"))
    return rows


def coverage_block(values, col, json, cov=None, when=None, so_far=None):
    """The denominators of the months in a block of their own: a table that compares, its source line at the end.
    cov: the denominators at another cut, by month (the as_of page). so_far: the value of the month not closed yet,
    which has its denominator too (web.md: one for each month the chart draws)."""
    rows = []
    months = FULL + ([S.MONTH_OPEN] if so_far is not None else [])
    values = {**values, **({S.MONTH_OPEN: so_far} if so_far is not None else {})}
    for m in months:
        collected, covered, weighted = (cov or COV)[m]
        low = S.low_coverage(m)
        # the mark sits in the first column, which stays in view when the table scrolls on a phone
        mark = (' <span class="words muted">so far</span>' if m not in FULL else
                ' <span class="words muted">low coverage</span>' if low else "")
        rows.append({"cells": [d(m) + mark, n(values[m]),
                               n(covered), n(collected), W.pct(weighted)], "cls": "low" if low else ""})
    return W.block(
        "coverage", "The denominator of each month",
        W.say("Collected: the relays collected at any time from the start of the month to the cut. Covered: those "
              f"whose sessions covered at least {q(90, '%')} of it. Weighted by events: the same ratio, each relay "
              f"weighted by its events in the {d(3)} months before. Under {q(80, '%')} the month is marked low coverage.")
        + W.table([C("Month", "key"), C(col, "num"), C("Relays covered", "num", k="covered"),
                   C("Collected", "num", k="collected"), C("Weighted by events", "num", k="weighted")],
                  rows, form="compare", dense=True),
        source=W.src(["bb.coverage_month"], json=json, sql_doc=SQL_DENOM, when=when))


OPEN = ("outlined: the month so far")
SQL_DENOM = "statistics#coverage"     # the query of the denominators of a month: its text in the docs
DENOM_NOTE = "-- the denominators of each month: statistics, coverage"


# ---------------------------------------------------------------- events
KINDS = [(7, "reaction", 23_904_112, 26_211_480), (1, "text note", 15_120_448, 2_721_680_640),
         (1059, "gift wrap", 3_501_906, 6_653_621_400), (6, "repost", 2_204_117, 1_102_058_500),
         (9735, "zap receipt", 1_480_003, 1_036_002_100), (0, "metadata", 812_330, 243_699_000),
         (3, "follows", 402_118, 40_211_800), (10002, "relay list", 301_207, 0), (30023, "long-form article", 41_880, 293_160_000)]
OTHER = CM["events"] - sum(k[2] for k in KINDS)
OTHER_BYTES = 1_904_118_330
OTHER_KINDS = 212
assert OTHER > 0


def gb(b):
    """A size in bytes with three significant figures: 2.72 GB, 26.2 MB."""
    for unit, f in (("GB", 1e9), ("MB", 1e6), ("kB", 1e3)):
        if b >= f:
            v = b / f
            return q(f"{v:.{2 if v < 10 else 1 if v < 100 else 0}f}", unit)
    return q(b, "B")



# the question forms: every page of a question has its form, its state variants too
def events_form(period="month", since="2025-12", until="2026-12", complete=None):
    return qform("/stats/events", [
        select("period", "One row per", ["day", "month"], period),
        W.field("since", "Created from", value=since, hint="a day or a month"),
        W.field("until", "Created to", value=until),
        W.field("month", "Only one", hint="empty: every month"),
        W.field("kinds", "Only these", hint="empty: every kind"),
        as_of_field(complete=complete or S.COMPLETE_TO)])


def replication_form():
    return qform("/stats/replication", [
        W.field("month", "Created in", value="2026-11"),
        W.field("kinds", "Only these", value="1"),
        select("count_by", "Relays to", ["seen_at_any_time", "held_at_last_audit", "content_groups"], "seen_at_any_time"),
        # as_of is kept per insert day only for seen_at_any_time (api.md#cut): the field is there only then
        as_of_field(hint=f"with <code>seen_at_any_time</code> only; empty: {d(S.COMPLETE_TO)}")])


def delay_form(month="2026-11", since="", until=""):
    return qform("/stats/delay", [
        W.field("month", "Created in", value=month) if month else W.field("month", "Created in", hint="empty: every month"),
        W.field("kinds", "Only these", value="1", hint=f"kind {d(1059)} is never counted"),
        W.field("since", "Created from", value=since) if since else W.field("since", "Created from", hint="empty: the first month"),
        W.field("until", "Created to", value=until) if until else W.field("until", "Created to", hint=f"empty: {d(S.MONTH)}"),
        as_of_field()])


def events_page():
    total_bytes = sum(k[3] for k in KINDS) + OTHER_BYTES
    form = events_form()
    figs = W.figs([(f"Created in {d(S.MONTH)}", W.big(CM["events"]), f"{gb(total_bytes)} of content"),
                   (f"Created on {W.day(S.DAY)}", n(LAST_DAY), "the last complete day"),
                   (f"Created in {d('2026-12')} so far", W.big(DEC_SO_FAR), f"to {W.day(S.COMPLETE_TO)}")],
                  "Events in short", source=W.src(["bb.kind_day"], json="/v1/stats/events?since=2025-12&until=2026-12",
                  sql="SELECT toStartOfMonth(day) AS month, sum(n) AS events, sum(bytes) AS content_bytes\nFROM bb.kind_day\n"
                      "WHERE day >= '2026-11-01'\nGROUP BY month\nORDER BY month;"))
    months = W.block(
        "per-month", "Per month",
        W.say(f"Denominator: {covered_words(S.MONTH)}. {low_words(['2025-12', '2026-03'])}")
        + W.chart("stats-events-month"),
        aside=f"by <code>created_at</code> month{SEP}{d('2025-12')} to {d('2026-12')}")
    cover = coverage_block(S.EVENTS_MONTH, "Events", "/v1/stats/events?period=month&since=2025-12&until=2026-12",
                           so_far=DEC_SO_FAR)
    days = W.block(
        "per-day", "Per day, last 30 days", W.chart("stats-events-day"),
        aside=f"by <code>created_at</code> day{SEP}{d('2026-11-09')} to {W.day(S.DAY)}")
    rows = [[a(f"/events?kinds={k}", d(k)), nm, n(v), W.pct(v / CM["events"]), gb(b)] for k, nm, v, b in KINDS]
    rows.append(['<span class="words">other</span>', f"{n(OTHER_KINDS)} other kinds", n(OTHER), W.pct(OTHER / CM["events"]), gb(OTHER_BYTES)])
    kinds = W.block(
        "by-kind", f"By kind, {d(S.MONTH)}",
        tbl([C("Kind", "key"), C("Name", "words", k="name"), C("Events", "num"), C("Share", "num"),
                 C("Content", "num")], rows, dense=True,
                cap=f"{n(CM['events'])} events created in {d(S.MONTH)}, {gb(total_bytes)} of content. Content is "
                        "the length of the content field: a kind stored <code>lean</code> keeps it with no content.")
        + W.say(f"Kinds {d('20000')} to {d('29999')} are not collected by this installation (level <code>skip</code>), "
                "so they are in no count."),
        source=W.src(["bb.kind_day", "bb.coverage_month"], json="/v1/stats/events?period=month&month=2026-11",
                     sql="SELECT kind, sum(n) AS events, sum(bytes) AS content_bytes\nFROM bb.kind_day\n"
                         "WHERE day >= '2026-11-01' AND day < '2026-12-01'\nGROUP BY kind\nORDER BY events DESC;\n"
                         + DENOM_NOTE))
    body = (head("Events per day, per month and kind", "/v1/stats/events?period=month&since=2025-12&until=2026-12",
                 f"by <code>created_at</code>{SEP}counts what this installation stored, among the relays it covered")
            + form + figs + W.grid(months, cover, days, kinds)
            + cite("events", "2025-12..2026-12, period month", covered_slot(S.MONTH_OPEN),
                   "events --period month --since 2025-12 --until 2026-12"))
    return W.Page("stats-events.html", "/stats/events", "Events", body, place="Statistics",
                  json="/v1/stats/events?period=month&since=2025-12&until=2026-12",
                  cli="bigbrotr stats events --period month --since 2025-12 --until 2026-12")


# ---------------------------------------------------------------- replication
REPL = [("1 relay", 1, 1, 4_620_117), ("2 relays", 2, 2, 2_190_044), ("3 to 5", 3, 5, 3_108_771),
        ("6 to 10", 6, 10, 2_410_338), ("11 to 20", 11, 20, 1_604_227), ("21 to 50", 21, 50, 902_115),
        ("51 or more", 51, None, 284_836)]
KIND1 = 15_120_448
assert sum(r[3] for r in REPL) == KIND1
COV_KIND = {1: S.KIND1_COVERED[0], 7: 1322, 0: 1330, 3: 1330, 10002: 1331}   # relays_covered(2026-11, K): at least the kind-less 1,294
REPL_KINDS = [(1, "text note", KIND1, 4_620_117, "3 to 5"), (7, "reaction", 23_904_112, 9_120_884, "2"),
              (0, "metadata", 812_330, 98_117, "11 to 20"), (3, "follows", 402_118, 61_330, "6 to 10"),
              (10002, "relay list", 301_207, 30_904, "11 to 20")]


def rng(s, unit="relays"):
    """"3 to 5 relays": each number a value in mono, the words and the unit in the text face, on one line."""
    parts = s.split(" to ")
    return (f'<span class="nowrap">{d(parts[0])}' + "".join(f'<span class="unit"> to </span>{d(x)}' for x in parts[1:])
            + f'<span class="unit">&nbsp;{unit}</span></span>')


def repl_rows(bins):
    out, cum = [], 0
    for label, lo, hi, v in bins:
        cum += v
        out.append((label, v, None, None))
    return out


def replication_page():
    form = replication_form()
    one = REPL[0][3]
    figs = W.figs([(f"Kind {d(1)}, created in {d(S.MONTH)}", n(KIND1), "events"),
                   ("Seen on one relay only", W.pct(one / KIND1), f"{n(one)} events"),
                   ("The median event", rng("3 to 5"), "seen holding it at any time")],
                  "Replication in short", source=W.src(["bb.replication"], json="/v1/stats/replication?month=2026-11&kinds=1",
                  sql="SELECT k AS relays, n AS events\nFROM bb.replication\nWHERE month = 202611 AND kind = 1\nORDER BY k;"))
    chart = W.block(
        "hist", "Relays seen holding each event at any time",
        W.say(f"Denominator: {covered_words(S.MONTH, 1, COV_KIND[1], 0.93)}. A relay that removed an event later still "
              "counts: it held it once. With <code>count_by</code> <code>held_at_last_audit</code> the relays whose "
              "latest removal has no return are left out; with <code>content_groups</code> relays that hold the same "
              f"events count once ({a('/stats/overlap', 'overlap')}). Counts are what this installation saw, among the "
              "relays it collects; a relay outside it may hold more.")
        + W.chart("stats-replication"),
        aside=f"kind {d(1)}{SEP}created {d(S.MONTH)}",
        source=None)
    rows = []
    for k, nm, v, on1, med in REPL_KINDS:
        rows.append([a(f"/stats/replication?month=2026-11&kinds={k}", d(k)), nm, n(v), W.pct(on1 / v), rng(med),
                     f"{n(COV_KIND[k])} of {n(CM['relays_collected'])}"])
    kinds = W.block(
        "kinds", f"By kind, {d(S.MONTH)}",
        tbl([C("Kind", "key"), C("Name", "words", k="name"), C("Events", "num"), C("On one relay", "num"),
                 C("Median", "num"), C("Relays covered", "num", k="covered", cls="w")], rows, size="mid", dense=True,
                cap="Each kind has its own denominator: a relay that skipped the kind does not cover it.")
        + W.more(a("/stats/replication?month=2026-11", "Every kind")),
        source=W.src(["bb.replication"], json="/v1/stats/replication?month=2026-11",
                     sql="SELECT kind, k AS relays, n AS events, relays_covered, relays_collected, weighted_ratio\n"
                         "FROM bb.replication\nWHERE month = 202611\nORDER BY kind, k;"))
    body = (head("Relays seen holding each event", "/v1/stats/replication?month=2026-11&kinds=1",
                 f"count by <code>seen_at_any_time</code>{SEP}provenance <code>all</code>")
            + form + figs + W.grid(chart, kinds)
            + cite("replication", "2026-11, kinds 1", f"relays covered {COV_KIND[1]:,} of {CM['relays_collected']:,}",
                   "replication --month 2026-11 --kinds 1"))
    return W.Page("stats-replication.html", "/stats/replication", "Replication", body, place="Statistics",
                  json="/v1/stats/replication?month=2026-11&kinds=1",
                  cli="bigbrotr stats replication --month 2026-11 --kinds 1")


# ---------------------------------------------------------------- active authors
AUTHORS = {"2025-12": 301_442, "2026-01": 352_118, "2026-02": 349_906, "2026-03": 318_227, "2026-04": 371_540,
           "2026-05": 380_112, "2026-06": 386_904, "2026-07": 395_331, "2026-08": 399_870, "2026-09": 404_226,
           "2026-10": 412_004, "2026-11": S.ACTIVE_MONTH}
AUTHORS_DEC = 268_551
WEEKS = [("2026-11-02", 151_220), ("2026-11-09", 153_904), ("2026-11-16", 155_117), ("2026-11-23", 157_092),
         ("2026-11-30", 158_330)]


def authors_page():
    form = qform("/stats/active-authors", [
        select("period", "One row per", ["day", "week", "month"], "month"),
        W.field("since", "Created from", value="2025-12"),
        W.field("until", "Created to", value="2026-12"),
        W.field("month", "Only one", hint="empty: every month")],
        note='No <code>as_of</code>: active authors keep only their last state. At an earlier cut: '
             f'<a href="{W.doc("api#sql-recipes")}">SQL recipe 12</a>.')
    figs = W.figs([(f"Monthly, {d(S.MONTH)}", n(S.ACTIVE_MONTH), "authors"),
                   (f"Weekly, from {W.day(WEEKS[-1][0])}", n(WEEKS[-1][1]), "authors"),
                   (f"Daily, {W.day(S.DAY)}", n(S.ACTIVE_DAY), "authors"),
                   ("Gift-wrap keys, apart", n(S.GIFT_WRAP_KEYS), "in no count")], "Active authors in short", source=W.src(["bb.active_authors"], json="/v1/stats/active-authors?since=2026-11&until=2026-11",
                  sql="SELECT period, start, n AS authors\nFROM bb.active_authors\nWHERE start >= '2026-11-01'\nORDER BY period, start;"))
    chart = W.block(
        "per-month", "Monthly active authors",
        W.say(f"Denominator: {covered_words(S.MONTH)}. {low_words(['2025-12', '2026-03'])}")
        + W.say(f"An author is a key with a stored event that is not a kind {d(1059)} gift wrap, active in a period when "
                f"such an event has its <code>created_at</code> in it. The {n(S.GIFT_WRAP_KEYS)} keys whose every event is "
                "a gift wrap are counted apart: each wrap is signed by a fresh random key, so such a key is not a "
                "person.")
        + W.chart("stats-authors-month"),
        aside=f"by <code>created_at</code>{SEP}{d('2025-12')} to {d('2026-12')}")
    weeks = W.block(
        "weeks", "Weekly, the last five weeks",
        W.table([C("Week from", "key"), C("Authors", "num")], [[W.day(w), n(v)] for w, v in WEEKS], form="plain", extra_cls="own",
                dense=True) + W.cap("A week starts on Monday, UTC."),
        source=W.src(["bb.active_authors"], json="/v1/stats/active-authors?period=week&since=2026-11-02&until=2026-12-06",
                     sql="SELECT start, n AS authors\nFROM bb.active_authors\nWHERE period = 'week' AND start >= '2026-11-02'\n"
                         "ORDER BY start;"))
    body = (head("Active authors per day, week and month", "/v1/stats/active-authors?period=month&since=2025-12&until=2026-12",
                 f"exact counts{SEP}gift-wrap keys apart")
            + form + figs + W.grid(chart, coverage_block(AUTHORS, "Authors", "/v1/stats/active-authors?period=month"
                                                                             "&since=2025-12&until=2026-12", so_far=AUTHORS_DEC), weeks)
            + cite("active-authors", "2025-12..2026-12, period month",
                   covered_slot(S.MONTH_OPEN),
                   "active-authors --period month --since 2025-12 --until 2026-12", as_of=False))
    return W.Page("stats-active-authors.html", "/stats/active-authors", "Active authors", body, place="Statistics",
                  json="/v1/stats/active-authors?period=month&since=2025-12&until=2026-12",
                  cli="bigbrotr stats active-authors --period month --since 2025-12 --until 2026-12")


# ---------------------------------------------------------------- deletions
DEL5 = {"2025-12": 141_204, "2026-01": 188_330, "2026-02": 176_118, "2026-03": 161_402, "2026-04": 197_884,
        "2026-05": 201_117, "2026-06": 199_406, "2026-07": 204_882, "2026-08": 207_331, "2026-09": 206_118,
        "2026-10": 211_904, "2026-11": 214_330}
DEL62 = {"2025-12": 22, "2026-01": 31, "2026-02": 27, "2026-03": 40, "2026-04": 38, "2026-05": 44, "2026-06": 41,
         "2026-07": 52, "2026-08": 47, "2026-09": 55, "2026-10": 58, "2026-11": 61}
TARGETS = {"id": 3_412_880, "id_not_stored": 1_204_117, "address": 201_334, "vanish": 2_104}
MARKED = {"deleted_by_id": 84_732, "deleted_by_address": 742_580, "vanished": 15_402}


def deletions_page():
    form = qform("/stats/deletions", [
        W.field("since", "Created from", value="2025-12"),
        W.field("until", "Created to", value="2026-11"),
        W.field("month", "Only one", hint="empty: every month"),
        W.field("kinds", "Only these", hint="empty: <code>5</code> deletion and <code>62</code> vanish"),
        as_of_field()])
    req = sum(DEL5.values()) + sum(DEL62.values())
    figs = W.figs([(f"Deletion requests, {d(S.MONTH)}", n(DEL5[S.MONTH]), f"kind {d(5)}"),
                   (f"Vanish requests, {d(S.MONTH)}", n(DEL62[S.MONTH]), f"kind {d(62)}"),
                   ("Current events marked", n(sum(MARKED.values())), "by a request of their author")],
                  "Deletions in short", source=W.src(["bb.kind_day", "bb.event"], json="/v1/stats/deletions?since=2025-12&until=2026-11",
                  sql="SELECT kind, sum(n) AS requests\nFROM bb.kind_day\nWHERE kind IN (5, 62) AND day >= '2026-11-01' AND day < '2026-12-01'\nGROUP BY kind;"))
    chart = W.block(
        "requests", f"Requests per month, kind {d(5)}",
        W.say(f"{n(req)} requests created {d('2025-12')} to {d(S.MONTH)}. Kind {d(5)} is drawn; the kind {d(62)} vanish "
              "requests are a column of the numbers. One request can name many targets, and many requests can name one.")
        + W.chart("stats-deletions-month"),
        aside=f"by <code>created_at</code> month{SEP}{d('2025-12')} to {d(S.MONTH)}")
    targets = W.block(
        "targets", "Targets, by type",
        W.table([C("Type", "key"), C("Targets", "num"), C("Which", "words", k="")],
                [[d(k), n(TARGETS[k]), w] for k, w in [
                    ("id", "the stored event has the request's author"),
                    ("id_not_stored", "no stored event has the id, so its author is not known"),
                    ("address", "the coordinate names the request's author"),
                    ("vanish", "the author")]], form="plain", extra_cls="own", dense=True)
        + W.say("Only the targets of the request's own author count: <span class=\"nowrap\">NIP-09</span> makes a request for another author's event "
                "invalid. Totals over the whole record."),
        span=6,
        source=W.src(["bb.deletion"], json="/v1/stats/deletions?since=2025-12&until=2026-11",
                     sql="SELECT tk, uniqExact(target) AS targets\nFROM bb.deletion\nGROUP BY tk;\n"
                         "-- the same-author rule of tk = 'e' joins bb.event_by_id (statistics, deletion)"))
    marked = W.block(
        "marked", "Current events marked",
        W.table([C("Mark", "key"), C("Events", "num")], [[d(k), n(v)] for k, v in MARKED.items()], form="plain", extra_cls="own",
                dense=True)
        + W.say("The current events (the latest version of each replaceable event and every other event) that a "
                "request marks. Events in the whole record that requests mark: "
                f'<a href="{W.doc("api#sql-recipes")}">SQL recipe 11</a>.')
        + W.say("With <code>as_of</code>, targets and marked are not shown: they keep only their last state."),
        span=6,
        # no bb view holds the marked totals of the current events: the JSON has them, the recipe gives the whole record
        source=W.src(["the current table"], json="/v1/stats/deletions?since=2025-12&until=2026-11", pg=True))
    body = (head("Deletion and vanish requests", "/v1/stats/deletions?since=2025-12&until=2026-11",
                 f'<span class="nowrap">NIP-09</span> kind {d(5)}{SEP}<span class="nowrap">NIP-62</span> kind {d(62)}')
            + form + figs + W.grid(chart, targets, marked)
            + cite("deletions", "2025-12..2026-11", "denominator none",
                   "deletions --since 2025-12 --until 2026-11"))
    return W.Page("stats-deletions.html", "/stats/deletions", "Deletions", body, place="Statistics",
                  json="/v1/stats/deletions?since=2025-12&until=2026-11",
                  cli="bigbrotr stats deletions --since 2025-12 --until 2026-11")


# ---------------------------------------------------------------- overlap
TOP6 = ["relay.damus.io", "nos.lol", "relay.primal.net", "relay.nostr.band", "nostr.wine", "relay.snort.social"]
EV6 = [31_204_118, 27_880_442, 24_510_906, 18_512_330, 6_204_330, 4_190_227]   # 2026-11, near the 30-day counts of the list
_I = {(0, 1): 22_104_330, (0, 2): 19_880_204, (0, 3): 15_104_226, (0, 4): 4_902_117, (0, 5): 3_510_118,
      (1, 2): 18_702_441, (1, 3): 14_220_334, (1, 4): 4_410_982, (1, 5): 3_304_402,
      (2, 3): 12_804_117, (2, 4): 4_004_118, (2, 5): 3_002_330,
      (3, 4): 3_904_227, (3, 5): 2_904_118, (4, 5): 1_402_441}


def shared(i, j):
    return _I[(min(i, j), max(i, j))]


OVERLAP = {"relays": TOP6, "sightings": EV6, "window": f"created {S.MONTH}",
           "share": [[None if i == j else shared(i, j) / EV6[i] for j in range(6)] for i in range(6)]}
GROUPED = [("r01.fleet.example", 31, 2_210_442), ("a.relays.example.org", 6, 880_117),
           ("nostr-1.example.net", 2, 412_330), ("eu.relay.example.com", 2, 120_904)]
STORED = 1000
ALONE = STORED - sum(g[1] for g in GROUPED)          # the relays in no group: each a group of one
GROUPS = ALONE + len(GROUPED)                        # distinct content groups


def pair_row(a_url, b_url, sh, ea, eb):
    jac = sh / (ea + eb - sh)
    aib, bia = sh / ea, sh / eb
    if aib >= 0.99 and bia >= 0.99 and sh >= 10_000:
        words = "one content group"
    elif aib >= 0.99:
        words = f"the events of {code_host(a_url)} are also on {code_host(b_url)}"
    elif bia >= 0.99:
        words = f"the events of {code_host(b_url)} are also on {code_host(a_url)}"
    else:
        words = "partial overlap: neither holds the other"
    return [W.relay("wss://" + a_url), W.relay("wss://" + b_url), n(sh), n(ea), n(eb), d(f"{jac:.3f}"), d(f"{aib:.3f}"),
            d(f"{bia:.3f}"), words]


PAIR_COLS = [C("Relay A", "key"), C("Relay B", "val", k="relay B", br=True), C("Shared", "num"),
             C("Events of A", "num", k="events A"), C("Events of B", "num", k="events B"),
             C("Jaccard", "num", k="Jaccard"), C("A in B", "num", k="A in B"), C("B in A", "num", k="B in A"),
             C("Reads", "words", k="")]
OVERLAP_SQL = ("SELECT relay_url, r2_url, n AS shared, events_a, events_b, jaccard, a_in_b, b_in_a\nFROM bb.overlap\n"
               "WHERE month = 202611 AND relay_url != r2_url\nORDER BY shared DESC\nLIMIT 100;")


def code_host(h):
    return f'<span class="d">{esc(h)}</span>'


def overlap_page():
    form = qform("/stats/overlap", [
        W.field("month", "Created in", value="2026-11"),
        W.field("group_containment", "A group from", value="0.99", hint="containment both ways"),
        W.field("group_min_shared", "and at least", value="10000", hint="shared events"),
        W.field("a", "One pair: relay", hint="wss://…, with b"), W.field("b", "and relay", hint="wss://…, with a")],
        note='No <code>as_of</code>: overlap keeps only its last state. At an earlier cut: '
             f'<a href="{W.doc("api#sql-recipes")}">SQL recipe 13</a>.')
    figs = W.figs([(f"Distinct content groups, {d(S.MONTH)}", n(GROUPS), f"of the {n(1000)} relays of the stored set"),
                   ("Groups of more than one relay", n(len(GROUPED)), f"{n(sum(g[1] for g in GROUPED))} relays in them"),
                   ("Group threshold", d("0.99"), f"containment both ways, and {n(10_000)} shared events at least")],
                  "Overlap in short", source=W.src(["bb.overlap"], json="/v1/stats/overlap?month=2026-11",
                  sql_doc="statistics#overlap"))
    matrix = W.block(
        "matrix", f"The six relays with the most events, {d(S.MONTH)}",
        W.say("Each cell is a containment: the share of the events of the relay of the row that relay of the column "
              "also holds. Partial history coverage also makes a relay look contained: read a pair with the "
              f"coverage of both relays ({a('/coverage?by=relay&month=2026-11', 'coverage')}).")
        + W.chart("stats-overlap"),
        aside=f"stored set: the {n(1000)} relays with the most events of the month")
    pairs_of = [(TOP6[0], TOP6[1], shared(0, 1), EV6[0], EV6[1]),
                (TOP6[0], TOP6[2], shared(0, 2), EV6[0], EV6[2]),
                ("r01.fleet.example", "r02.fleet.example", 2_208_117, 2_210_442, 2_209_330),
                ("small.relay.example", TOP6[0], 98_204, 98_812, EV6[0]),
                (TOP6[1], TOP6[2], shared(1, 2), EV6[1], EV6[2])]
    rows = [pair_row(*p) for p in sorted(pairs_of, key=lambda p: -p[2])]       # ORDER BY shared DESC, as the SQL says
    pairs = W.block(
        "pairs", "Pairs",
        tbl(PAIR_COLS, rows, size="wide", dense=True,
                cap="Jaccard: shared over the events of either. A in B: the share of the events of A that B also "
                        "holds. One-way containment joins no group: a small relay whose users' clients also write to a "
                        "large relay is contained in it with no copy between the two.")
        + W.more(a("/stats/overlap?month=2026-11&limit=100", "Every pair of the month")),
        source=W.src(["bb.overlap"], json="/v1/stats/overlap?month=2026-11",
                     sql=OVERLAP_SQL))
    grows = [[W.relay("wss://" + h), n(k), n(ev)] for h, k, ev in GROUPED]
    groups = W.block(
        "groups", "Content groups of more than one relay",
        tbl([C("First relay of the group", "key"), C("Relays", "num"), C("Events", "num")], grows, dense=True,
                cap=f"A group is a set of relays joined by pairs that each hold at least {d('0.99')} of the other's "
                        f"events and share at least {n(10_000)}. The other {n(ALONE)} relays of the "
                        "stored set are groups of one. A threshold in the form changes the URL, never a stored fact."),
        source=W.src(["bb.overlap"], json="/v1/stats/overlap?month=2026-11",
                     sql_doc="statistics#overlap"))
    body = (head("Overlap between relays", "/v1/stats/overlap?month=2026-11",
                 f"Jaccard and containment per pair{SEP}provenance <code>all</code>")
            + form + figs + W.grid(matrix, pairs, groups)
            + cite("overlap", "2026-11, group_containment 0.99, group_min_shared 10000", "denominator none",
                   "overlap --month 2026-11", as_of=False))
    return W.Page("stats-overlap.html", "/stats/overlap", "Overlap", body, place="Statistics",
                  json="/v1/stats/overlap?month=2026-11", cli="bigbrotr stats overlap --month 2026-11")


PAIR_A, PAIR_B = "relay.damus.io", "small.relay.example"
PAIR_QS = f"a=wss://{PAIR_A}&b=wss://{PAIR_B}&since=2026-09&until=2026-11"
PAIR_NOT_STORED = ["2026-09", "2026-10"]          # small.relay.example was outside the 1,000 relays with the most events


def overlap_pair_page():
    """Fields a and b: the stored item of one pair for each month of the filter, with events_a and events_b; a month
    where a relay is outside the stored set has no item, and not_stored names it with SQL recipe 13 (api.md#res-stats)."""
    form = qform("/stats/overlap", [
        W.field("since", "Created from", value="2026-09"), W.field("until", "Created to", value="2026-11"),
        W.field("a", "One pair: relay", value=f"wss://{PAIR_A}", hint="wss://…, with b"),
        W.field("b", "and relay", value=f"wss://{PAIR_B}", hint="wss://…, with a")],
        note="The stored item of the pair for each month; no count runs for it.")
    row = pair_row(PAIR_A, PAIR_B, 98_204, EV6[0], 98_812)
    stored = W.block(
        "pair", f"The pair, {d(S.MONTH)}",
        tbl(PAIR_COLS, [row], size="wide", dense=True,
            cap="Read from the rows the overlap table already has: events of A and events of B are its rows of each "
                "relay with itself."),
        source=W.src(["bb.overlap"], json=f"/v1/stats/overlap?{PAIR_QS}",
                     sql="SELECT month, relay_url, r2_url, n AS shared, events_a, events_b, jaccard, a_in_b, b_in_a\n"
                         "FROM bb.overlap\nWHERE month >= 202609 AND month <= 202611\n"
                         f"  AND relay_url = 'wss://{PAIR_A}' AND r2_url = 'wss://{PAIR_B}'\nORDER BY month;"))
    missing = W.block(
        "not-stored", "Months with no stored item",
        W.say(" and ".join(d(m) for m in PAIR_NOT_STORED) + f": <b>not in the stored set</b>. {code_host(PAIR_B)} was "
              f"not among the {n(STORED)} relays with the most events of the month, so the table has no pair for it. "
              f"<a href=\"{W.doc('api#sql-recipes')}\">SQL recipe 13</a> counts the pair from the record."),
        source=W.src([], json=f"/v1/stats/overlap?{PAIR_QS}", words="<code>not_stored</code> of the document"))
    body = (head("Overlap between relays", f"/v1/stats/overlap?{PAIR_QS}", "one pair")
            + form + W.grid(stored, missing)
            + cite("overlap", f"2026-09..2026-11, a wss://{PAIR_A}, b wss://{PAIR_B}", "denominator none",
                   f"overlap --since 2026-09 --until 2026-11 --a wss://{PAIR_A} --b wss://{PAIR_B}", as_of=False))
    return W.Page("stats-overlap-pair.html", f"/stats/overlap?{PAIR_QS}", "Overlap: one pair", body, place="Statistics",
                  json=f"/v1/stats/overlap?{PAIR_QS}",
                  cli=f"bigbrotr stats overlap --since 2026-09 --until 2026-11 --a wss://{PAIR_A} --b wss://{PAIR_B}",
                  state="one pair (a and b): the stored item, and the months not in the stored set")


# ---------------------------------------------------------------- delay
DELAY = [("before `created_at`", 48_117), ("< 2 s", 8_902_334), ("2 to 4 s", 1_822_409), ("4 to 8 s", 904_118),
         ("8 to 16 s", 512_330), ("16 to 32 s", 301_227), ("32 to 64 s", 208_114), ("64 to 128 s", 141_204),
         ("128 to 256 s", 98_330), ("256 to 512 s", 82_117), ("512 to 1,024 s", 81_230), ("1,024 to 3,600 s", 108_558),
         ("3,600 s or more", 643_928)]
LIVE1 = sum(v for _, v in DELAY)
LATE = {"unclassified": 98_117, "sync": 512_330, "backdated": 33_481}
LATE_TOTAL = sum(LATE.values())
assert LATE_TOTAL == DELAY[-1][1]               # late is the last bucket: 3,600 s or more
DELAY_KINDS = [(1, "text note", LIVE1, DELAY[1][1], LATE_TOTAL, DELAY[0][1]),
               (7, "reaction", 22_801_330, 17_904_226, 402_117, 61_904),
               (6, "repost", 2_011_448, 1_402_880, 98_330, 4_117),
               (9735, "zap receipt", 1_440_226, 1_301_884, 8_204, 2_330),
               (0, "metadata", 698_117, 402_331, 61_204, 1_904),
               (3, "follows", 352_904, 240_117, 22_881, 702)]


def delay_page():
    form = delay_form()
    figs = W.figs([("First live arrivals", n(LIVE1), f"kind {d(1)}, created {d(S.MONTH)}"),
                   (f"Under {q(2, 's')} after <code>created_at</code>", W.pct(DELAY[1][1] / LIVE1), f"{n(DELAY[1][1])} events"),
                   (f"Late, {q(1, 'h')} or more", n(LATE_TOTAL), W.pct(LATE_TOTAL / LIVE1) + " of them"),
                   ("Before <code>created_at</code>", n(DELAY[0][1]), "dated in the future of their arrival")],
                  "Delay in short", source=W.src(["bb.delay_first"], json="/v1/stats/delay?month=2026-11&kinds=1",
                  sql="SELECT sum(n) AS live, sumIf(n, b = -1) AS before, sumIf(n, late != 'no') AS late\nFROM bb.delay_first\nWHERE month = 202611 AND kind = 1;"))
    chart = W.block(
        "hist", "Time from <code>created_at</code> to the first live arrival",
        W.say(f"Of the {n(KIND1)} kind {d(1)} events created in {d(S.MONTH)}, {n(LIVE1)} had a live arrival here; "
              f"the other {n(KIND1 - LIVE1)} came only by history, which has no arrival time. "
              f"<code>created_at</code> has whole seconds and client clocks differ by seconds, so a delay under {q(2, 's')} "
              f"reads “{q('< 2', 's')}”.")
        + W.chart("stats-delay"),
        aside=f"kind {d(1)}{SEP}created {d(S.MONTH)}{SEP}live arrivals at this host only")
    late = W.block(
        "late", "Late first live arrivals, by class",
        tbl([C("Class", "key"), C("Events", "num"), C("What it means", "words", k="")],
                [[d("sync"), n(LATE["sync"]), f"the relay sent at least {n(20)} late events in the same minute: a sync or "
                                              "a rebroadcast of old events"],
                 [d("backdated"), n(LATE["backdated"]), "a history session of another relay covered its "
                                                       "<code>created_at</code> before it arrived anywhere, without it"],
                 [d("unclassified"), n(LATE["unclassified"]), "the rest"]], size="mid", dense=True,
                cap=f"A first live arrival {q(1, 'h')} or more after <code>created_at</code>. Partial history "
                        "coverage and NIP-59 dates are causes too: a class is not a judgement of the author."),
        source=W.src(["bb.delay_first"], json="/v1/stats/delay?month=2026-11&kinds=1",
                     sql="SELECT late, sum(n) AS events\nFROM bb.delay_first\nWHERE month = 202611 AND kind = 1 AND "
                         "late != 'no'\nGROUP BY late;"))
    rows = [[a(f"/stats/delay?month=2026-11&kinds={k}", d(k)), nm, n(v), W.pct(u2 / v), n(lt), n(bf)]
            for k, nm, v, u2, lt, bf in DELAY_KINDS]
    kinds = W.block(
        "kinds", f"By kind, {d(S.MONTH)}",
        tbl([C("Kind", "key"), C("Name", "words", k="name"), C("First live arrivals", "num", k="live"),
                 C("Under&nbsp;2&nbsp;s", "num", k="under 2 s"), C("Late", "num"), C("Before <code>created_at</code>", "num", k="before")], rows,
                size="mid", dense=True,
                cap=f"Kind {d(1059)} is left out: NIP-59 sets the <code>created_at</code> of a gift wrap up to two "
                        "days in the past, so its delay says nothing."),
        source=W.src(["bb.delay_first"], json="/v1/stats/delay?month=2026-11",
                     sql="SELECT kind, sum(n) AS events, sumIf(n, b <= 1 AND b >= 0) AS under_2_s,\n"
                         "       sumIf(n, late != 'no') AS late, sumIf(n, b = -1) AS before\nFROM bb.delay_first\n"
                         "WHERE month = 202611\nGROUP BY kind\nORDER BY events DESC;"))
    body = (head("Delay of the first live arrival", "/v1/stats/delay?month=2026-11&kinds=1",
                 f"by kind{SEP}kind {d(1059)} left out{SEP}live arrivals at this host only")
            + form + figs + W.grid(chart, late, kinds)
            + cite("delay", "2026-11, kinds 1", "denominator none", "delay --month 2026-11 --kinds 1"))
    return W.Page("stats-delay.html", "/stats/delay", "Delay", body, place="Statistics",
                  json="/v1/stats/delay?month=2026-11&kinds=1", cli="bigbrotr stats delay --month 2026-11 --kinds 1")


# ---------------------------------------------------------------- the questions
def questions(state=None):
    """The rows of the index: each question with its one-line answer and "complete to". With no answer (state
    "monitor" or "first"), the questions only, and the reason once under them."""
    q_ = [("events", "Events", "per day, per month and kind"),
          ("replication", "Replication", "relays seen holding each event"),
          ("active-authors", "Active authors", "per day, week and month"),
          ("deletions", "Deletions", "deletion and vanish requests"),
          ("overlap", "Overlap", "which relays hold the same events"),
          ("delay", "Delay", "time to the first live arrival")]
    if state:
        why = {"monitor": "not collected: this installation runs only the census",
               "first": "no closed insert day yet"}[state]
        return (W.table([C("Question", "key", cls="w"), C("Asks", "words", k="")],
                        [[a(f"/stats/{s}", nm), w] for s, nm, w in q_], form="plain")
                + W.say(f"The answer now, of every question: {W.unknown(why)}"))
    ans = {
        "events": f"{W.big(CM['events'])} created in {d(S.MONTH)}; {n(LAST_DAY)} on {W.day(S.DAY)}",
        "replication": f"{d(S.MONTH)}, kind {d(1)}: {W.pct(REPL[0][3] / KIND1)} of events seen on one relay only; the "
                       f"median event on {rng('3 to 5')}",
        "active-authors": f"{n(S.ACTIVE_MONTH)} in {d(S.MONTH)}; {n(S.ACTIVE_DAY)} on {W.day(S.DAY)}; gift-wrap keys apart",
        "deletions": f"{n(DEL5[S.MONTH])} deletion and {n(DEL62[S.MONTH])} vanish requests created in {d(S.MONTH)}",
        "overlap": f"{d(S.MONTH)}: {n(GROUPS)} distinct content groups among the {n(1000)} relays of the stored set",
        "delay": f"{d(S.MONTH)}, kind {d(1)}: {W.pct(DELAY[1][1] / LIVE1)} of first live arrivals under 2 s after "
                 "<code>created_at</code>",
    }
    rows = [[a(f"/stats/{slug}", name), what, ans[slug], W.day(S.COMPLETE_TO)] for slug, name, what in q_]
    return W.table([C("Question", "key", cls="w"), C("Asks", "words", k=""), C("The answer now", "words", k="answer", br=True),
                    C("Complete to", "time", k="complete to")], rows, size="wide")


def index_page():
    body = (head("Statistics", None, "one page per question",
                 "counts of what this installation saw, among the relays it covered", back=False)
            + W.block("questions", "Questions",
                      W.say(f"Each page has its chart, its table, the denominator of each month and a line to cite. "
                            f"The statistics of one relay are on its page ({a('/relays/wss/relay.damus.io', 'an example')}).")
                      + questions(),
                      source=W.src(["bb.kind_day", "bb.replication", "bb.active_authors", "bb.deletion", "bb.overlap",
                                    "bb.delay_first"], words="each answer is a field of its question's document",
                                   sql="SELECT tbl, done_ins, state\nFROM bb.derived_state\nORDER BY tbl;")))
    return W.Page("stats.html", "/stats", "Statistics", body, place="Statistics", json=["/v1/stats/events", "/v1/stats/replication",
                  "/v1/stats/active-authors", "/v1/stats/deletions", "/v1/stats/overlap", "/v1/stats/delay"])


# ---------------------------------------------------------------- states
BEHIND_TO = "2026-12-04"
# the denominators at that cut: 3 relays were first read after 12-04, so both months count 1,479 collected relays
BEHIND_COV = {S.MONTH: (1479, 1291, 0.91), S.MONTH_OPEN: (1479, 1236, 0.90)}


def behind_page():
    lag = q(4, "days")
    note = W.notice("warn", f"Statistics are behind: complete to {d(BEHIND_TO)}",
                    f"The statistics job has not finished an insert day since {d(BEHIND_TO)}, {lag} behind the last closed "
                    f"insert day {W.day(S.DAY)} (alert <code>DerivedLag</code>, since {W.at('2026-12-06 00:30Z')}). "
                    "Events still arrive and are stored; the days after "
                    f"{d(BEHIND_TO)} are not counted yet: the chart shows them hatched, never as a drop.",
                    ways=["bigbrotr status", "docker compose ps maintain"])
    days = W.block(
        "per-day", "Per day, last 30 days",
        W.say(f"Denominator at this cut: {n(BEHIND_COV[S.MONTH][1])} of {n(BEHIND_COV[S.MONTH][0])} collected relays "
              f"covered {d(S.MONTH)}; {d('2026-12')} so far: {n(BEHIND_COV[S.MONTH_OPEN][1])} of "
              f"{n(BEHIND_COV[S.MONTH_OPEN][0])}. {d('2026-12-05')} to "
              f"{W.day(S.DAY)}: not counted yet, hatched. They appear when the job catches up.")
        + W.chart("stats-behind-day"),
        aside=f"by <code>created_at</code> day{SEP}complete to {d(BEHIND_TO)}{SEP}{lag} behind")
    body = (W.title("Events per day, per month and kind", json="/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                    sub=[a("/stats", "Statistics"), f"complete to {W.day(BEHIND_TO)}", f"{lag} behind"])
            + events_form("day", "2026-11-09", "2026-12-08", complete=BEHIND_TO) + note + W.grid(days)
            + cite("events", "2026-11-09..2026-12-08, period day", covered_slot(S.MONTH_OPEN, BEHIND_COV),
                   "events --period day --since 2026-11-09 --until 2026-12-08", cut_to=BEHIND_TO))
    return W.Page("stats-events-behind.html", "/stats/events", "Events", body, place="Statistics", verdict="warn",
                  json="/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                  cli="bigbrotr stats events --period day --since 2026-11-09 --until 2026-12-08", state="statistics behind (DerivedLag)")


PROV_MONTHS = ["2026-01", "2026-02", "2026-03", "2026-04", "2026-05", "2026-06", "2026-07", "2026-08", "2026-09",
               "2026-10", "2026-11"]
PROV_LIVE = {"2026-01": 8_904_220, "2026-04": 10_210_118, "2026-05": 10_880_402, "2026-06": 11_402_330, "2026-07": 12_104_117, "2026-08": 12_611_904, "2026-09": 12_880_412,
             "2026-10": 13_410_226, "2026-11": LIVE1}


def provenance_page():
    note = W.notice("note", "Provenance recorded for 9 of 11 months",
                    f"Provenance was <code>all</code> from {W.day('2026-01-02')}, <code>off</code> from {W.day('2026-02-01')} "
                    f"to {W.day('2026-03-31')}, and is <code>all</code> again from {W.day('2026-04-01')}. A delay needs a "
                    "live sighting, so the two months in between are not recorded: they are hatched, never drawn as zero. Turning provenance on records sightings "
                    "from then on; it cannot bring back the past.",
                    ways=["bigbrotr config check"])
    chart = W.block(
        "per-month", "First live arrivals per month",
        W.say(f"Total of the months with provenance: {n(sum(PROV_LIVE.values()))} first live arrivals of kind "
              f"{d(1)}, provenance recorded for {d(9)} of {d(11)} months.")
        + W.chart("stats-delay-provenance"),
        aside=f"kind {d(1)}{SEP}created {d('2026-01')} to {d(S.MONTH)}")
    body = (head("Delay of the first live arrival", "/v1/stats/delay?since=2026-01&until=2026-11&kinds=1",
                 f"by kind{SEP}live arrivals at this host only")
            + delay_form("", "2026-01", "2026-11") + note + W.grid(chart)
            + cite("delay", "2026-01..2026-11, kinds 1", "denominator none",
                   "delay --since 2026-01 --until 2026-11 --kinds 1"))
    return W.Page("stats-delay-provenance.html", "/stats/delay", "Delay", body, place="Statistics",
                  json="/v1/stats/delay?since=2026-01&until=2026-11&kinds=1",
                  cli="bigbrotr stats delay --since 2026-01 --until 2026-11 --kinds 1",
                  state="provenance off, then on")


LIST = [("1 relay", 1_402_118), ("2 relays", 880_442), ("3 to 5", 1_204_330), ("6 to 12", 611_904)]
LIST_N = 12


def list_page():
    note = W.notice("note", f"This installation collects a list of {n(LIST_N)} relays",
                    "Every count is of the relays of the list, not of the network: an event seen on one relay of the "
                    "list may be on many relays outside it.",
                    ways=["bigbrotr relay list"])
    chart = W.block(
        "hist", f"Relays seen holding each event at any time, of the {n(LIST_N)} relays this installation collects",
        W.say(f"Denominator: {n(11)} of the {n(LIST_N)} collected relays covered {d(S.MONTH)} for <span class=\"nowrap\">kind {d(1)}</span>, "
              f"{W.pct(0.96)} weighted by events. A relay outside the list: not collected.")
        + W.chart("stats-replication-list"),
        aside=f"kind {d(1)}{SEP}created {d(S.MONTH)}")
    body = (head("Relays seen holding each event", "/v1/stats/replication?month=2026-11&kinds=1",
                 f"count by <code>seen_at_any_time</code>")
            + replication_form() + note + W.grid(chart)
            + cite("replication", "2026-11, kinds 1", "relays covered 11 of 12", "replication --month 2026-11 --kinds 1",
                   config="7d20c9b1e4a6"))
    return W.Page("stats-replication-list.html", "/stats/replication", "Replication", body, place="Statistics",
                  json="/v1/stats/replication?month=2026-11&kinds=1",
                  cli="bigbrotr stats replication --month 2026-11 --kinds 1", state="a relay list in place of the registry")


GOOD_AT = "2026-12-09 08:31:02Z"       # the last good state of replication, before the rebuild
GOOD_AT_DT = datetime(2026, 12, 9, 8, 31, 2, tzinfo=UTC)


def rebuilding_page():
    note = W.notice("note", f"Rebuilding since {W.at('2026-12-09 08:31Z')}; numbers as of {W.day(S.COMPLETE_TO)}",
                    f"The replication table is being rebuilt after a reload of the relay map (map {d(14)} to {d(15)}). "
                    f"Until the rebuild ends, this page reads the last good state: complete to {W.day(S.COMPLETE_TO)}, "
                    f"built with map {d(14)}. The counts below do not yet use map {d(15)}.",
                    ways=["bigbrotr status"])
    one = REPL[0][3]
    figs = W.figs([(f"Kind {d(1)}, created in {d(S.MONTH)}", n(KIND1), "events"),
                   ("Seen on one relay only", W.pct(one / KIND1), f"{n(one)} events"),
                   ("The median event", rng("3 to 5"), "seen holding it at any time")],
                  "Replication in short", source=W.src(["bb.replication"], json="/v1/stats/replication?month=2026-11&kinds=1",
                  sql="SELECT k AS relays, n AS events\nFROM bb.replication\nWHERE month = 202611 AND kind = 1\nORDER BY k;"))
    chart = W.block(
        "hist", "Relays seen holding each event at any time",
        W.say(f"Denominator: {covered_words(S.MONTH, 1, COV_KIND[1], 0.93)}. Relays are counted with map {d(14)}.")
        + W.chart("stats-replication-rebuilding"),
        aside=f"kind {d(1)}{SEP}created {d(S.MONTH)}")
    body = (head("Relays seen holding each event", "/v1/stats/replication?month=2026-11&kinds=1",
                 f"count by <code>seen_at_any_time</code>{SEP}rebuilding")
            + replication_form() + note + figs + W.grid(chart)
            + cite("replication", "2026-11, kinds 1", f"relays covered {COV_KIND[1]:,} of {CM['relays_collected']:,}",
                   "replication --month 2026-11 --kinds 1"))
    # every number here is the last good state: its source lines and the header say the time of that state
    body = body.replace(f"as of {W.asof()}", f"as of {W.at(GOOD_AT)}")
    return W.Page("stats-replication-rebuilding.html", "/stats/replication", "Replication", body, place="Statistics",
                  json="/v1/stats/replication?month=2026-11&kinds=1",     # the header keeps as_of_ms; no alert fires
                  cli="bigbrotr stats replication --month 2026-11 --kinds 1", state="a table that is being rebuilt")


def monitor_page():
    body = (head("Statistics", None, "one page per question", back=False).replace(
                f"complete to {W.day(S.COMPLETE_TO)}", "not collected")
            + W.notice("note", "Not collected: this installation runs only the census",
                       "It checks relays and measures their health; it asks no relay for events, so no statistic of "
                       f"events, authors or replication exists here. The relay pages ({a('/relays', 'relays')}) have "
                       "the checks and the health. To count events, the installation needs the collect role.",
                       ways=W.MONITOR_WAYS)
            + W.block("questions", "Questions", questions("monitor"),
                      source=W.src(["bb.derived_state"], words="the roles of the installation, from its meta document",
                                   sql="SELECT tbl, done_ins, state\nFROM bb.derived_state\nORDER BY tbl;")))
    return W.Page("stats-monitor-only.html", "/stats", "Statistics", body, place="Statistics", json=["/v1/meta"],
                  disabled=W.MONITOR_OFF, state="monitor only")


def first_start_page():
    body = (head("Statistics", None, "one page per question", back=False).replace(
                f"complete to {W.day(S.COMPLETE_TO)}", "no complete insert day yet")
            + W.notice("note", "No statistics yet",
                       f"The statistics job counts closed insert days. The first one is {W.day('2026-12-09')}; the job "
                       f"closes it at about {W.at('2026-12-10 00:30Z')}. Until then no count is complete, so none is "
                       "shown, not even a zero.",
                       f"Events are already stored: {a('/events', 'the event list')} shows them as they arrive.",
                       ways=["bigbrotr status"])
            + W.block("questions", "Questions", questions("first"),
                      source=W.src(["bb.derived_state"], words="no table has a closed insert day", when=W.at("2026-12-09 10:41:30Z"),
                                   sql="SELECT tbl, done_ins, state\nFROM bb.derived_state\nORDER BY tbl;")))
    return W.Page("stats-first-start.html", "/stats", "Statistics", body, place="Statistics", json=["/v1/meta"],
                  as_of=W.at("2026-12-09 10:41:30Z"),
                  state="before the first complete insert day")


AS_OF_DAY = "2026-12-01"
# the same months with insert days up to 2026-12-01 only: late rows of history had not arrived yet
EVENTS_THEN = {m: v for m, v in S.EVENTS_MONTH.items()}
EVENTS_THEN.update({"2026-09": 54_388_204, "2026-10": 56_802_117, "2026-11": 55_904_330})
COV_THEN = (CM["relays_collected"] - 6, 1287, 0.90)   # 2026-11 at that cut, computed again from the sessions that had ended
# every month at that cut: relays_collected(M) counts the relays read from the start of M to the cut, so the 6 relays
# first read after 2026-12-01 leave every month; a month already closed keeps its covered relays
COV_AT_CUT = {m: (c - 6, cov, w) for m, (c, cov, w) in COV.items()} | {S.MONTH: COV_THEN}


def as_of_page():
    form = qform("/stats/events", [
        select("period", "One row per", ["day", "month"], "month"),
        W.field("since", "Created from", value="2025-12", hint="a day or a month"),
        W.field("until", "Created to", value="2026-11"),
        W.field("month", "Only one", hint="empty: every month"),
        W.field("kinds", "Only these", hint="empty: every kind"),
        as_of_field(AS_OF_DAY, hint=f"the newest is {d(S.COMPLETE_TO)}")])
    note = W.notice("note", f"As of insert day {d(AS_OF_DAY)}: the numbers as they were then",
                    f"Only rows inserted up to the end of {W.day(AS_OF_DAY)} are counted, and the denominators are "
                    "computed again from the sessions that had ended by then. Rows that arrived later, mostly history, "
                    f"are in the numbers of today: {a('/stats/events', 'complete to ' + W.day(S.COMPLETE_TO))}.",
                    f"{d(S.MONTH)}: {n(EVENTS_THEN[S.MONTH])} then, {n(S.EVENTS_MONTH[S.MONTH])} now.")
    months = W.block(
        "per-month", "Per month",
        W.say(f"Denominator: {n(COV_THEN[1])} of {n(COV_THEN[0])} collected relays covered {d(S.MONTH)} at that cut, "
              f"{W.pct(COV_THEN[2])} weighted by events. {low_words(['2025-12', '2026-03'], COV_AT_CUT)}")
        + W.chart("stats-events-as-of"),
        aside=f"by <code>created_at</code> month{SEP}cut ins ≤ {d(AS_OF_DAY)}")
    body = (W.title("Events per day, per month and kind", json=f"/v1/stats/events?period=month&since=2025-12&until=2026-11&as_of={AS_OF_DAY}",
                    sub=[a("/stats", "Statistics"), f"as of insert day {W.day(AS_OF_DAY)}", "by <code>created_at</code>"])
            + form + note + W.grid(months, coverage_block(EVENTS_THEN, "Events", f"/v1/stats/events?period=month&since=2025-12&until=2026-11&as_of={AS_OF_DAY}",
                                                          cov=COV_AT_CUT, when=f"insert day {W.day(AS_OF_DAY)}"))
            + cite("events", "2025-12..2026-11, period month", covered_slot(S.MONTH, COV_AT_CUT),
                   "events --period month --since 2025-12 --until 2026-11", cut_to=AS_OF_DAY))
    return W.Page("stats-events-as-of.html", "/stats/events", "Events", body, place="Statistics",
                  json=f"/v1/stats/events?period=month&since=2025-12&until=2026-11&as_of={AS_OF_DAY}",
                  cli=f"bigbrotr stats events --period month --since 2025-12 --until 2026-11 --as-of {AS_OF_DAY}",
                  state="the numbers as of an earlier insert day")


# ---------------------------------------------------------------- the charts of these pages
def _months_chart(values, open_value, what, above, col_value, tip):
    return {"rows": month_rows(values, open_value), "what": what, "above": above, "tip": tip,
            "col_label": "Month", "col_value": col_value}


BEHIND_DAYS = {"days": H.DAYS["days"],             # the last 30 days; those after BEHIND_TO have no count yet
               # cut at BEHIND_TO: the last days counted miss the rows that arrived late, after the cut
               "values": [round(v * {0: .90, 1: .95, 2: .98, 3: .99}.get((date.fromisoformat(BEHIND_TO) - x.date()).days, .995))
                          if x.strftime("%Y-%m-%d") <= BEHIND_TO else None for x, v in zip(H.DAYS["days"], H.DAYS["values"])],
               "missing": "not counted yet"}

CHARTS = {
    "stats-events-month": {"form": "hbars", "src": ["bb.kind_day", "bb.coverage_month"], "asof": S.AS_OF,
                           "data": _months_chart(S.EVENTS_MONTH, DEC_SO_FAR, "Events per created_at month",
                                                 "events per `created_at` month; hatched: low coverage; "
                                                 + OPEN, "Events", "events")},
    "stats-events-as-of": {"form": "hbars", "src": ["bb.kind_day", "bb.session"], "asof": S.AS_OF,
                           "asof_words": f'as of insert day <span class="nowrap">{AS_OF_DAY}</span>',
                           "data": _months_chart(EVENTS_THEN, None, "Events per created_at month, as of insert day 2026-12-01",
                                                 "events per `created_at` month, rows inserted up to 2026-12-01; hatched: "
                                                 "low coverage", "Events", "events")},
    "stats-events-day": {"form": "columns", "src": ["bb.kind_day"], "api": "stats-events-day", "asof": S.AS_OF,
                         "data": dict(H.DAYS, what="Events per created_at day, last 30 days", above="events per day",
                                      below="`created_at` day (UTC), 2026", tip="events", col_day="Day",
                                      col_value="Events")},
    "stats-replication": {"form": "hbars", "src": ["bb.replication"], "asof": S.AS_OF,
                          "data": {"rows": repl_rows(REPL), "what": "Events by the number of relays seen holding them",
                                   "above": f"relays seen holding the event at any time; kind 1, created {S.MONTH}",
                                   "tip": "events", "col_label": "Relays", "col_value": "Events",
                                   "caption": f"{KIND1:,} events of kind 1 created in {S.MONTH}."}},
    "stats-authors-month": {"form": "hbars", "src": ["bb.active_authors", "bb.coverage_month"], "asof": S.AS_OF,
                            "data": _months_chart(AUTHORS, AUTHORS_DEC, "Monthly active authors",
                                                  "authors active in the month; hatched: low coverage; " + OPEN,
                                                  "Authors", "authors")},
    "stats-deletions-month": {"form": "hbars", "src": ["bb.kind_day"], "asof": S.AS_OF,
                              "data": {"rows": [(m, DEL5[m], None, None) for m in FULL],
                                       "what": "Deletion requests per created_at month",
                                       "above": "kind 5 events per `created_at` month", "tip": "requests",
                                       "col_label": "Month", "col_value": "Kind 5",
                                       "more": [("Kind 62", [DEL62[m] for m in FULL])]}},
    "stats-overlap": {"form": "overlap", "src": ["bb.overlap"], "asof": S.AS_OF, "data": OVERLAP},
    "stats-delay": {"form": "hbars", "src": ["bb.delay_first"], "asof": S.AS_OF,
                    "data": {"rows": [(lab, v, None, None) for lab, v in DELAY],
                             "what": "First live arrivals by delay after created_at",
                             "above": f"first live arrivals; kind 1, created {S.MONTH}; the buckets double up to "
                                      "1,024 s",
                             "below": "1,024 s = 17 min 4 s; 3,600 s = 1 h, where late starts",
                             "tip": "events", "col_label": "Delay", "col_value": "Events"}},
    "stats-behind-day": {"form": "columns", "src": ["bb.kind_day"], "api": "stats-behind-day", "asof": S.AS_OF,
                         "data": dict(BEHIND_DAYS, what="Events per created_at day, to the last day counted",
                                      above="events per day", below="`created_at` day (UTC), 2026; hatched: not counted "
                                                                      "yet, complete to 2026-12-04",
                                      tip="events", col_day="Day", col_value="Events")},
    "stats-delay-provenance": {"form": "hbars", "src": ["bb.delay_first"], "asof": S.AS_OF,
                               "data": {"rows": [(m, PROV_LIVE.get(m), None if m in PROV_LIVE else "nr", None)
                                                 for m in PROV_MONTHS],
                                        "what": "First live arrivals per month",
                                        "above": "first live arrivals of kind 1 per `created_at` month; "
                                                 "hatched: not recorded, provenance was off",
                                        "tip": "events", "col_label": "Month", "col_value": "Events"}},
    "stats-replication-list": {"form": "hbars", "src": ["bb.replication"], "asof": S.AS_OF,
                               "data": {"rows": [(lab, v, None, None) for lab, v in LIST],
                                        "what": "Events by the number of listed relays seen holding them",
                                        "above": f"relays seen holding the event; kind 1, created {S.MONTH}",
                                        "tip": "events", "col_label": "Relays", "col_value": "Events"}},
}
# the rebuilding page draws the last good state: the same bars, with the time of that state
CHARTS["stats-replication-rebuilding"] = dict(CHARTS["stats-replication"], asof=GOOD_AT_DT, api="stats-replication")

API = {
    "stats-events-as-of": ("/v1/stats/events?period=month&since=2025-12&until=2026-11&as_of=2026-12-01",
                           "SELECT toStartOfMonth(day) AS month, sum(n) AS events\nFROM bigbrotr.kind_day FINAL\n"
                           "WHERE ins <= toUInt16(toDate('2026-12-01')) AND day >= '2025-12-01' AND day < '2026-12-01'\n"
                           "GROUP BY month\nORDER BY month;\n-- the denominators at that cut, with the coverage of the "
                           "sessions: statistics, coverage"),
    "stats-events-month": ("/v1/stats/events?period=month&since=2025-12&until=2026-12",
                           "SELECT toStartOfMonth(day) AS month, sum(n) AS events\nFROM bb.kind_day\n"
                           "WHERE day >= '2025-12-01' AND day <= '2026-12-08'\nGROUP BY month\nORDER BY month;\n" + DENOM_NOTE),
    "stats-events-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                         "SELECT day, sum(n) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                         "GROUP BY day\nORDER BY day;"),
    "stats-replication": ("/v1/stats/replication?month=2026-11&kinds=1",
                          "SELECT k AS relays, n AS events\nFROM bb.replication\nWHERE month = 202611 AND kind = 1\n"
                          "ORDER BY k;"),
    "stats-authors-month": ("/v1/stats/active-authors?period=month&since=2025-12&until=2026-12",
                            "SELECT start, n AS authors\nFROM bb.active_authors\nWHERE period = 'month' AND start >= '2025-12-01'\n"
                            "ORDER BY start;\n" + DENOM_NOTE),
    "stats-deletions-month": ("/v1/stats/deletions?since=2025-12&until=2026-11",
                              "SELECT toStartOfMonth(day) AS month, kind, sum(n) AS requests\nFROM bb.kind_day\n"
                              "WHERE kind IN (5, 62) AND day >= '2025-12-01' AND day < '2026-12-01'\nGROUP BY month, kind\nORDER BY month, kind;"),
    "stats-overlap": ("/v1/stats/overlap?month=2026-11",
                      "SELECT relay_url, r2_url, a_in_b, b_in_a\nFROM bb.overlap\nWHERE month = 202611 AND relay_url != r2_url\n"
                      "ORDER BY relay_url, r2_url;"),
    "stats-delay": ("/v1/stats/delay?month=2026-11&kinds=1",
                    "SELECT b, late != 'no' AS late, sum(n) AS events\nFROM bb.delay_first\nWHERE month = 202611 AND "
                    "kind = 1\nGROUP BY b, late\nORDER BY late, b;\n-- b 0 and 1 make < 2 s; b 11 and 12 not late make "
                    "1,024 to 3,600 s;\n-- late makes 3,600 s or more"),
    "stats-behind-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                         "SELECT day, sum(n) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                         "GROUP BY day\nORDER BY day;"),
    "stats-delay-provenance": ("/v1/stats/delay?since=2026-01&until=2026-11&kinds=1",
                               "SELECT month, sum(n) AS events\nFROM bb.delay_first\nWHERE month >= 202601 AND month <= 202611 "
                               "AND kind = 1\nGROUP BY month\nORDER BY month;"),
    "stats-replication-list": ("/v1/stats/replication?month=2026-11&kinds=1",
                               "SELECT k AS relays, n AS events\nFROM bb.replication\nWHERE month = 202611 AND kind = 1\n"
                               "ORDER BY k;"),
}


def pages():
    return [index_page(), events_page(), replication_page(), authors_page(), deletions_page(), overlap_page(), overlap_pair_page(),
            delay_page(), as_of_page(), behind_page(), provenance_page(), list_page(), rebuilding_page(), monitor_page(),
            first_start_page()]
