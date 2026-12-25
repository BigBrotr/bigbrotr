"""Statistics (`/stats`, `/stats/{question}`): the catalogue of the questions by theme, and one page per question
on one template (web.md#stats-index, #stats-page).

A question page has the same parts in the same order (qpage()): the breadcrumb `Statistics › <theme>`; the title, the
question in words; the answer, up to four figures with their period and their change; one sentence of meaning, the
field `meaning` of the document; the chart with "The numbers" and one line of denominator; "Change the question", a
form whose fields are the parameters of the API, with period links over it; the detail tables; "How it is counted",
closed; "Use these numbers" (the cite line, the permalink with the cut, JSON, CSV, SQL, the command); three related
questions.

Files: stats.html (the index), stats-events.html, stats-replication.html, stats-authors.html, stats-deletions.html,
stats-overlap.html, stats-delay.html; the states (web.md#states): stats-events-as-of.html (an earlier insert day),
stats-events-behind.html (statistics behind), stats-deletions-as-of.html (a part not kept per insert day on a page
that answers), stats-delay-provenance.html (provenance off, then on), stats-replication-list.html (a relay list in
place of the registry), stats-replication-rebuilding.html (a table that is being rebuilt), stats-overlap-pair.html
(one pair), stats-monitor-only.html (monitor only), stats-first-start.html (no complete insert day yet).
"""
import random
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


# ---------------------------------------------------------------- the template of a question page
# The themes of the index (web.md#stats-index): the anchor of each on /stats, and its name.
THEMES = [("size", "Size and growth"), ("keys", "Keys and authors"), ("relays", "Relays"),
          ("spread", "Spread and dependence"), ("speed", "Speed"), ("removal", "Removal and deletion"),
          ("outbox", "The outbox model"), ("protocol", "Protocol"), ("money", "Money and graph")]
THEME = dict(THEMES)
PREV = "2026-10"                                      # the month before the last complete month: the base of a change
# `meaning` on the documents of v0.4 and v0.5, `format=csv` on a statistics route and `compare=` are asked of
# api.md#res-stats (the statistics review: I10, rules 6.6 and 6.5): the mark of every question page
ASKED = W.provisional("I10", "format=csv", "compare=")
HOW_MORE = (f'Whose view this is, and what "seen", "covered" and "unknown" mean: {a("/about", "About")}. '
            f'The denominators of every month: {a("/coverage", "Coverage")}.')


def crumb(theme):
    """Where the page is, in one line over its title: Statistics › the theme, which is an anchor of the index."""
    return ('<nav class="back" aria-label="Where this page is">' + a("/stats", "Statistics") + " › "
            + f'<a href="{W.href("/stats")}#{theme}">{THEME[theme]}</a></nav>')


def title(question, json, facts=(), csv=None, complete=S.COMPLETE_TO, complete_words=None):
    """The title line: the question in words; its twins at the right; under it the short facts and "complete to"."""
    out = W.title(question, json=json, sub=[*facts, complete_words or f"complete to {W.day(complete)}"])
    if csv:
        out = out.replace(f'<a class="twin" href="{esc(json)}">JSON</a>',
                          f'<span class="twin"><a href="{esc(json)}">JSON</a>{SEP}<a href="{esc(csv)}">CSV</a></span>')
    return out


def answer(items, source=None):
    """The answer: up to four figures in the form of the tiles of the home, each with its period in its label and
    its change under it; then the source line of the summary that they read."""
    return W.tiles(items, "The answer") + (f'<div class="figs-src">{source}</div>' if source else "")


def meaning(text):
    """One sentence of meaning: the field `meaning` of the document, printed unchanged."""
    return f'<p class="lede meaning">{text}</p>'


def before(value, period=PREV):
    """The second line of a figure that is a share or a bucket: its value in the period before. A change of a share
    is read from the two values; no percent of a percent is printed."""
    return f"{value} in {d(period)}"


def periods(route, items, label="period"):
    """The period links over the form: each a URL of the same question. items: (words, query, current)."""
    return W.filters([(label, [(w, f"{route}?{qs}", cur, None) for w, qs, cur in items])], label="Periods").replace(
        '<dl class="filters"', '<dl class="filters periods"')


def change_block(action, fields, links="", note="", span=4):
    """"Change the question": the period links, then the form. Its fields are the parameters of the question, with
    the names of the API. It stands beside the chart on a wide screen and after it on a phone."""
    return W.block("change", "Change the question", links + qform(action, fields, note), span=span)


def chart_block(bid, head_, chart, denom=None, aside=None, span=8, pre="", post="", when=None, charts=None, api=None):
    """The chart of a question with "The numbers", one line of denominator under it, and its source line. The chart
    entry has "src_line": False: the block carries the source, so that the denominator stands over it. charts, api:
    the CHARTS and API dicts of the module that draws the chart (default: this one)."""
    entry, (json, sql) = (charts or CHARTS)[chart], (api or API)[chart]
    line = f'<p class="denom">{denom}</p>' if denom else ""
    return W.block(bid, head_, pre + W.chart(chart) + line + post, aside=aside, span=span,
                   source=W.src(entry["src"], json=json, sql=sql, when=when))


def denom(month, kind=None, covered=None, cov=None, words="covered"):
    """The line of denominator of a month, in the words of web.md#stats: "1,301 of 1,482 collected relays covered
    2026-11 for kind 1"; a page of every kind prints the kind-less form. The word "covered" leads to the coverage."""
    collected, cov_, _ = (cov or COV)[month]
    k = f' for <span class="nowrap">kind {d(kind)}</span>' if kind is not None else ""
    low = f'{SEP}{a("/coverage", "low coverage")}' if S.low_coverage(month) and cov is None else ""
    return f'{n(covered or cov_)} of {n(collected)} collected relays {a("/coverage", words)} {d(month)}{k}{low}'


def wide_only(block):
    """A block that a phone does not draw: a matrix, where the ranked list over it stands in its place."""
    return block.replace('<section class="block', '<section class="block wide-only', 1)


def related(items):
    """Related questions, three links: (words, path)."""
    links = "".join(a(path, words) for words, path in items)
    return f'<nav class="partnav" aria-label="Related questions"><span class="lab">Related</span>{links}</nav>'


def use(question, filt, denom_, cmd, json, as_of=True, link=None, sql=None, sql_doc=None, config=None, cut_to=None,
        csv=True):
    """"Use these numbers": the cite string of the document (api.md#cut), printed unchanged; the permalink with the
    cut, or for a table that keeps only its last state the sentence of web.md#stats-page; JSON; CSV; the SQL; the
    command. A question kept only in its last state refuses as_of (api.md#cut): its command has none."""
    cut = S.CITE_CUT.replace("config 3c1f9a02e7d4", f"config {config}") if config else S.CITE_CUT
    to = cut_to or S.COMPLETE_TO
    cut = cut.replace(f"cut ins ≤ {S.COMPLETE_TO}", f"cut ins ≤ {to}")
    text = (f"bigbrotr {W.VERSION_MARK} · {question} {filt} · {cut} · {denom_} · bigbrotr stats {cmd}"
            + (f" --as-of {to}" if as_of else ""))
    last_state = "This table keeps only its last state. A link shows the numbers of the day it is opened."
    return W.use_numbers(text, link=link if as_of else None,
                         link_note="the same numbers at any later time: the cut is in the address" if as_of else last_state,
                         json=json, csv=(json + ("&" if "?" in json else "?") + "format=csv") if csv else None,
                         sql=sql, sql_doc=sql_doc, cli=f"bigbrotr stats {cmd}" + (f" --as-of {to}" if as_of else ""))


def qpage(file, route, question, theme, *, json, cli, facts=(), note="", answer_="", meaning_=None, main=(), details=(),
          how=(), use_="", related_=(), public=True, description=None, complete=S.COMPLETE_TO, complete_words=None,
          how_more=None, csv=True, extra="", **kw):
    """One question page, the ten parts in their order. public: an anonymous reader in public mode (the default);
    a state whose notice holds commands for the operator is drawn for a token holder."""
    csv_ = (json + ("&" if "?" in json else "?") + "format=csv") if csv else None
    body = (ASKED + crumb(theme) + title(question, json, facts, csv_, complete, complete_words) + note + answer_
            + (meaning(meaning_) if meaning_ else "")
            + (W.grid(*main, cls="qmain") if main else "")
            + (W.grid(*details) if details else "") + extra
            + (W.how(list(how), more=how_more or HOW_MORE) if how else "")
            + use_ + (related(related_) if related_ else ""))
    if public:
        kw.update(operator=False, public=True, description=description)
    return W.Page(file, route, question, body, place="Statistics", json=json, cli=cli, **kw)


# ---------------------------------------------------------------- parts that every statistics page has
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


def covered_slot(month, cov=None):
    """The denominator slot of events and authors: the kind-less coverage of the last month of the answer."""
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


def coverage_block(values, col, json, cov=None, when=None, so_far=None, span=6):
    """The denominators of the months in a block of their own, its source line at the end. cov: the denominators at
    another cut, by month (the as_of page). so_far: the month not closed yet has its denominator too (web.md: one for
    each month that the chart draws). The value of each month is in "The numbers" of the chart; what the columns mean
    is in "How it is counted"."""
    rows = []
    months = FULL + ([S.MONTH_OPEN] if so_far is not None else [])
    for m in months:
        collected, covered, weighted = (cov or COV)[m]
        low = S.low_coverage(m)
        mark = (' <span class="words muted">so far</span>' if m not in FULL else
                ' <span class="words muted">low coverage</span>' if low else "")
        rows.append({"cells": [d(m) + mark, n(covered), n(collected), W.pct(weighted)], "cls": "low" if low else ""})
    return W.block(
        "coverage", "The denominator of each month",
        W.table([C("Month", "key"), C("Relays covered", "num", k="covered"),
                 C("Collected", "num", k="collected"), C("Weighted by events", "num", k="weighted")],
                rows, form="list", dense=True),
        span=span, source=W.src(["bb.coverage_month"], json=json, sql_doc=SQL_DENOM, when=when))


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
def events_form(period="month", since="2025-12", until="2026-12", complete=None, as_of=""):
    return [select("period", "One row per", ["day", "month"], period),
            W.field("since", "Created from", value=since, hint="a day or a month"),
            W.field("until", "Created to", value=until),
            W.field("month", "Only one", hint="empty: every month"),
            W.field("kinds", "Only these", hint="empty: every kind"),
            as_of_field(as_of, complete=complete or S.COMPLETE_TO)]


def events_periods(current="12 months"):
    items = [("last month", "period=day&month=2026-11"), ("3 months", "period=month&since=2026-09&until=2026-11"),
             ("12 months", "period=month&since=2025-12&until=2026-12"), ("all", "period=month")]
    return periods("/stats/events", [(w, qs, w == current) for w, qs in items])


def replication_form():
    return [W.field("month", "Created in", value="2026-11"),
            W.field("kinds", "Only these", value="1"),
            select("count_by", "Relays to", ["seen_at_any_time", "held_at_last_audit", "content_groups"], "seen_at_any_time"),
            # as_of is kept per insert day only for seen_at_any_time (api.md#cut): the field is there only then
            as_of_field(hint=f"with <code>seen_at_any_time</code> only; empty: {d(S.COMPLETE_TO)}")]


REPL_PERIODS = [(S.MONTH, "month=2026-11&kinds=1", True), ("2026-10", "month=2026-10&kinds=1", False),
                ("2026-09", "month=2026-09&kinds=1", False)]


def delay_form(month="2026-11", since="", until=""):
    return [W.field("month", "Created in", value=month) if month else W.field("month", "Created in", hint="empty: every month"),
            W.field("kinds", "Only these", value="1", hint=f"kind {d(1059)} is never counted"),
            W.field("since", "Created from", value=since) if since else W.field("since", "Created from", hint="empty: the first month"),
            W.field("until", "Created to", value=until) if until else W.field("until", "Created to", hint=f"empty: {d(S.MONTH)}"),
            as_of_field()]


EVENTS_JSON = "/v1/stats/events?period=month&since=2025-12&until=2026-12"
EVENTS_CLI = "events --period month --since 2025-12 --until 2026-12"
EVENTS_MEANING = ("Distinct events seen, by the day or the month of <code>created_at</code> and by kind, with the bytes of "
                  "their content.")
COVERAGE_HOW = (f"The denominator of a month. Collected: the relays collected at any time from the start of the month to "
                f"the cut. Covered: those whose sessions covered at least {q(90, '%')} of it. Weighted by events: the same "
                f"share, each relay weighted by its events in the {d(3)} months before. Under {q(80, '%')} the month is "
                "marked low coverage and drawn hatched: the number is shown; it counts less of the network.")
OTHER_HERE = ("Another installation collects from other relays and sees other numbers. A count is what was seen here, "
              "among the relays that this installation collects from.")
EVENTS_HOW = [
    "An event counts once, in the day and the month of its <code>created_at</code>, the time that the author signed. An "
    "author can sign any time: a month can still grow while history sessions bring older events.",
    "Seen: counted from what this installation received. A later prune does not lower a count.",
    f"Left out: every kind at level <code>skip</code>, here kinds {d('20000')} to {d('29999')}. Content is the length of "
    "the content field: a kind stored <code>lean</code> keeps the length with no content.",
    COVERAGE_HOW,
    "The month so far is outlined. It is not complete, so no change is printed against it.",
    OTHER_HERE,
]
EVENTS_RELATED = [("How many keys signed an event?", "/stats/authors"), ("The headline numbers over time", "/stats/summary"),
                  ("Which kinds are in use?", "/kinds")]
TOTAL_BYTES = sum(k[3] for k in KINDS) + OTHER_BYTES
DAY_BEFORE = "2026-12-07"


def events_answer(then=None):
    """The figures of the events page. then: the events of the months at an earlier cut (the as_of page): the month
    and its change at that cut; the day and the month so far are of the newest cut only."""
    ev = then or S.EVENTS_MONTH
    month = dict(label=f"Events seen, {d(S.MONTH)}", num=W.big(ev[S.MONTH]),
                 lines=[W.change(ev[S.MONTH] / ev[PREV] - 1, d(PREV), W.big(ev[PREV])),
                        f"{gb(TOTAL_BYTES)} of content" if not then else f"{n(S.EVENTS_MONTH[S.MONTH])} at the newest cut"])
    if then:
        return answer([month], W.src(["bb.kind_day"], json=f"/v1/stats/events?period=month&month=2026-11&as_of={AS_OF_DAY}",
                                     sql=API["stats-events-as-of"][1], when=f"insert day {W.day(AS_OF_DAY)}"))
    prev_day = H.DAYS["values"][-2]
    return answer([
        month,
        dict(label=f"Events seen, {W.day(S.DAY)}", num=n(LAST_DAY),
             lines=[W.change(LAST_DAY / prev_day - 1, W.day(DAY_BEFORE), n(prev_day)), "the last complete day"]),
        dict(label=f"Events seen, {d(S.MONTH_OPEN)} so far", num=W.big(DEC_SO_FAR),
             lines=[f"to {W.day(S.COMPLETE_TO)}", "a month that is not closed has no change"]),
        dict(label=f"Kinds seen, {d(S.MONTH)}", num=n(len(KINDS) + OTHER_KINDS),
             lines=[f"kind {d(7)}: {W.pct(KINDS[0][2] / CM['events'])} of the events", f"kind {d(1)}: {W.pct(KINDS[1][2] / CM['events'])}"]),
    ], W.src(["bb.kind_day"], json="/v1/stats/events?period=month&since=2026-10&until=2026-12",
             sql="SELECT toStartOfMonth(day) AS month, sum(events) AS events, sum(received_bytes) AS received_bytes\n"
                 "FROM bb.kind_day\nWHERE day >= '2026-10-01'\nGROUP BY month\nORDER BY month;"))


def events_kinds(span=6):
    rows = [[a(f"/kinds/{k}", d(k)), nm,
             a(f"/events?kinds={k}&since=2026-11-01&until=2026-11-30", n(v)),
             W.pct(v / CM["events"]), gb(b)] for k, nm, v, b in KINDS]
    rows.append(['<span class="words">other</span>', f"{n(OTHER_KINDS)} other kinds", n(OTHER), W.pct(OTHER / CM["events"]), gb(OTHER_BYTES)])
    return W.block(
        "by-kind", f"By kind, {d(S.MONTH)}",
        tbl([C("Kind", "key"), C("Name", "words", k="name"), C("Events", "num"), C("Share", "num"),
             C("Content", "num")], rows, dense=True,
            cap=f"{n(CM['events'])} events of {d(S.MONTH)}, {gb(TOTAL_BYTES)} of content. A kind leads to its page, a "
                "count to its events."),
        span=span,
        source=W.src(["bb.kind_day"], json="/v1/stats/events?period=month&month=2026-11",
                     sql="SELECT kind, sum(events) AS events, sum(received_bytes) AS received_bytes\nFROM bb.kind_day\n"
                         "WHERE day >= '2026-11-01' AND day < '2026-12-01'\nGROUP BY kind\nORDER BY events DESC;"))


def events_page():
    months = chart_block("per-month", "Events per month", "stats-events-month", denom=denom(S.MONTH),
                         aside=f"by <code>created_at</code> month{SEP}{d('2025-12')} to {d('2026-12')}")
    days = chart_block("per-day", "Events per day, last 30 days", "stats-events-day", span=12,
                       aside=f"by <code>created_at</code> day{SEP}{W.day('2026-11-09')} to {W.day(S.DAY)}")
    cover = coverage_block(S.EVENTS_MONTH, "Events", EVENTS_JSON, so_far=DEC_SO_FAR)
    return qpage("stats-events.html", "/stats/events", "How many events were seen?", "size",
                 json=EVENTS_JSON, cli=f"bigbrotr stats {EVENTS_CLI}",
                 facts=["by <code>created_at</code>", f"{d('2025-12')} to {d('2026-12')}"],
                 answer_=events_answer(), meaning_=EVENTS_MEANING,
                 main=[months, change_block("/stats/events", events_form(), events_periods())],
                 details=[days, events_kinds(), cover], how=EVENTS_HOW,
                 use_=use("events", "2025-12..2026-12, period month", covered_slot(S.MONTH_OPEN), EVENTS_CLI, EVENTS_JSON,
                          link=f"/stats/events?period=month&since=2025-12&until=2026-12&as_of={S.COMPLETE_TO}",
                          sql=API["stats-events-month"][1]),
                 related_=EVENTS_RELATED,
                 description=(f"{CM['events'] / 1e6:.1f} M events seen in {S.MONTH}; {LAST_DAY:,} on {S.DAY}. "
                              f"Data to {S.COMPLETE_TO}."))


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
    return [(label, v, None, None) for label, lo, hi, v in bins]


def repl_shares(bins):
    """The share and the cumulative share of each bucket, in percent with one decimal: columns of "The numbers"."""
    total, cum, one, out = sum(b[3] for b in bins), 0, [], []
    for _, _, _, v in bins:
        cum += v
        one.append(round(v / total * 100, 1))
        out.append(round(cum / total * 100, 1))
    return [("Share, %", one), ("Cumulative share, %", out)]


REPL_JSON = "/v1/stats/replication?month=2026-11&kinds=1"
REPL_CLI = "replication --month 2026-11 --kinds 1"
REPL_MEANING = ("For each event of a month: the number of collected relays that were seen holding it at any time, a "
                "relay that removed it later included.")
REPL_HOW = [
    "Each event of the month counts once, by the number of collected relays that were seen holding it at any time: a "
    "relay that served it, or that listed its id in a NIP-77 set. A relay that removed the event later still counts: it "
    "held it once.",
    "The month is the month of <code>created_at</code>, the time that the author signed. A month can still grow: "
    "history sessions bring older events.",
    f"Left out: the restricted kinds ({d(4)}, {d(78)}, {d(1059)}, {d(30078)}), which relays serve only to a party, and "
    "every kind at level <code>skip</code>.",
    f"The denominator is the collected relays that covered the month for the kind: their sessions covered at least "
    f"{q(90, '%')} of it. Each kind has its own: a relay that skipped the kind does not cover it. Under {q(80, '%')} the "
    "month is marked low coverage.",
    f"With <code>count_by</code> <code>held_at_last_audit</code> the relays whose latest removal has no return are left "
    f"out. With <code>content_groups</code> relays that hold the same events count once ({a('/stats/overlap', 'overlap')}).",
    "Another installation collects from other relays and sees other numbers: an event seen on one relay here may be "
    "on relays outside this installation.",
]
KIND1_PREV = 14_386_725                                   # kind 1 events created in 2026-10


def repl_answer():
    one, six = REPL[0][3], sum(r[3] for r in REPL[3:])
    return answer([
        dict(label=f"Notes, {d(S.MONTH)}", num=n(KIND1),
             lines=[W.change(KIND1 / KIND1_PREV - 1, d(PREV), n(KIND1_PREV)), f"kind {d(1)}, by <code>created_at</code>"]),
        dict(label="On one relay only", num=W.pct(one / KIND1), lines=[f"{n(one)} notes", before(W.pct(0.314))]),
        dict(label="The median note", num=rng("3 to 5"), lines=["seen holding it at any time", before(rng("3 to 5"))]),
        dict(label="On 6 relays or more", num=W.pct(six / KIND1), lines=[f"{n(six)} notes", before(W.pct(0.339))]),
    ], W.src(["bb.replication_summary"], json=REPL_JSON,
             sql="SELECT events, relays_p50, one_relay, one_relay_share\nFROM bb.replication_summary\n"
                 "WHERE month = '2026-11-01' AND kind = 1;"))


def repl_kinds():
    rows = []
    for k, nm, v, on1, med in REPL_KINDS:
        rows.append([a(f"/kinds/{k}", d(k)), nm, n(v), a(f"/stats/replication?month=2026-11&kinds={k}", W.pct(on1 / v)), rng(med),
                     f"{n(COV_KIND[k])} of {n(CM['relays_collected'])}"])
    return W.block(
        "kinds", f"By kind, {d(S.MONTH)}",
        tbl([C("Kind", "key"), C("Name", "words", k="name"), C("Events", "num"), C("On one relay", "num"),
             C("Median", "num"), C("Relays covered", "num", k="covered", cls="w")], rows, size="mid", dense=True,
            cap="The five kinds with the most events that have a denominator of their own. A share leads to the "
                "question for that kind.")
        + W.more(a("/stats/replication?month=2026-11", "Every kind")),
        source=W.src(["bb.replication"], json="/v1/stats/replication?month=2026-11",
                     sql="SELECT kind, relays_min, relays_max, events, relays_covered, relays_collected\n"
                         "FROM bb.replication\nWHERE month = '2026-11-01'\nORDER BY kind, relays_min;"))


REPL_RELATED = [("How many relays hold most of the events?", "/stats/relay-cover"),
                ("Which relays hold the same events?", "/stats/overlap"),
                ("How fast does an event arrive?", "/stats/delay")]


def replication_page():
    chart = chart_block("hist", "Notes by the number of relays seen holding them", "stats-replication",
                        denom=denom(S.MONTH, 1, COV_KIND[1]),
                        aside=f"kind {d(1)}{SEP}by <code>created_at</code>, {d(S.MONTH)}")
    return qpage("stats-replication.html", "/stats/replication", "On how many relays was each event seen?", "spread",
                 json=REPL_JSON, cli=f"bigbrotr stats {REPL_CLI}",
                 facts=[f"kind {d(1)}", d(S.MONTH), "count by <code>seen_at_any_time</code>"],
                 answer_=W.provisional("I1") + repl_answer(), meaning_=REPL_MEANING,
                 main=[chart, change_block("/stats/replication", replication_form(), periods("/stats/replication", REPL_PERIODS, "month"))],
                 details=[repl_kinds()], how=REPL_HOW,
                 use_=use("replication", "2026-11, kinds 1", f"relays covered {COV_KIND[1]:,} of {CM['relays_collected']:,}",
                          REPL_CLI, REPL_JSON, link=f"/stats/replication?month=2026-11&kinds=1&as_of={S.COMPLETE_TO}",
                          sql=API["stats-replication"][1]),
                 related_=REPL_RELATED,
                 description=(f"Kind 1, {S.MONTH}: the median note was seen on 3 to 5 relays; "
                              f"{REPL[0][3] / KIND1 * 100:.1f} % on one relay only. Data to {S.COMPLETE_TO}."))


# ---------------------------------------------------------------- keys that signed an event (the authors)
# the 13 months of the home tile (H.KEYS13, 2025-11 to 2026-11); a month with low coverage has its value here, and is
# drawn hatched
AUTHORS = {m: v for m, v in zip(H.MONTHS13[1:], H.KEYS13[1:])}
AUTHORS.update({"2025-12": 301_442, "2026-03": 351_227})
assert AUTHORS[S.MONTH] == S.ACTIVE_MONTH and AUTHORS[PREV] == H.KEYS_PREV and None not in AUTHORS.values()
AUTHORS_DEC = 268_551
# ISO weeks, Monday first: the week, its first day, the keys
WEEKS = [("2026-W45", "2026-11-02", 151_220), ("2026-W46", "2026-11-09", 153_904), ("2026-W47", "2026-11-16", 155_117),
         ("2026-W48", "2026-11-23", 157_092), ("2026-W49", "2026-11-30", 158_330)]


def _author_days():
    """Keys that signed an event per created_at day, the last 30 days: fewer on a weekend; the last is S.ACTIVE_DAY."""
    import random
    rnd = random.Random(23)
    vals = [int(60_400 + rnd.gauss(0, 900) - (2_600 if dd.weekday() >= 5 else 0)) for dd in H.DAYS["days"]]
    vals[-1] = S.ACTIVE_DAY
    return vals


AUTHOR_DAYS = _author_days()
AUTHORS_JSON = "/v1/stats/authors?period=month&since=2025-12&until=2026-12"
AUTHORS_CLI = "authors --period month --since 2025-12 --until 2026-12"
AUTHORS_MEANING = ("Keys with an event whose <code>created_at</code> is in the period, the kinds of one-time keys left out: "
                   "exact counts per day, week and month.")
AUTHORS_HOW = [
    f"A key counts once in a period when a stored event of it, of another kind than {d(445)} and {d(1059)}, has its "
    "<code>created_at</code> in that period. A key is not a person: a relay monitor and a zap server sign events too.",
    "The day, the week and the month are three counts, each exact. A month is not the sum of its days: a key that "
    "signed on ten days counts once in the month. A week starts on Monday, UTC.",
    f"The one-time keys are counted apart: each group message (kind {d(445)}) and each gift wrap (kind {d(1059)}) is "
    "signed by a fresh random key, so a key with no other event is not an author.",
    COVERAGE_HOW,
    "These counts keep only their last state: a month read today holds the keys of the events that arrived since.",
    OTHER_HERE,
]
AUTHORS_RELATED = [("How many events were seen?", "/stats/events"), ("How many keys use each kind?", "/stats/authors-per-kind"),
                   ("Do keys come back?", "/stats/cohorts")]


def authors_form():
    return [select("period", "One row per", ["day", "week", "month"], "month"),
            W.field("since", "Created from", value="2025-12"),
            W.field("until", "Created to", value="2026-12"),
            W.field("month", "Only one", hint="empty: every month")]


def authors_answer():
    wk, prev_wk = WEEKS[-1], WEEKS[-2]
    # "wrote a note": authors of kind 1 in author_volume_month (q-110); "new": author_cohort (q-111)
    return (W.provisional("q-110", "q-111") + answer([
        dict(label=f"Keys that signed an event, {d(S.MONTH)}", num=n(S.ACTIVE_MONTH),
             lines=[W.change(S.ACTIVE_MONTH / AUTHORS[PREV] - 1, d(PREV), n(AUTHORS[PREV])),
                    f"{n(274_002)} on two days or more{SEP}{n(212_400)} wrote a note{SEP}{n(38_100)} new"]),
        dict(label=f"The same, week {d(wk[0])}", num=n(wk[2]),
             lines=[W.change(wk[2] / prev_wk[2] - 1, d(prev_wk[0]), n(prev_wk[2])), f"from Monday {W.day(wk[1])}"]),
        dict(label=f"The same, {W.day(S.DAY)}", num=n(S.ACTIVE_DAY),
             lines=[W.change(S.ACTIVE_DAY / AUTHOR_DAYS[-2] - 1, W.day(DAY_BEFORE), n(AUTHOR_DAYS[-2])), "the last complete day"]),
    ], W.src(["bb.active_authors"], json="/v1/stats/authors?since=2026-11&until=2026-11",
             sql="SELECT period, start, authors\nFROM bb.active_authors\nWHERE start >= '2026-11-01'\nORDER BY period, start;")))


def authors_page():
    months = chart_block("per-month", "Keys per month", "stats-authors-month", denom=denom(S.MONTH),
                         aside=f"by <code>created_at</code> month{SEP}{d('2025-12')} to {d('2026-12')}",
                         post=f'<p class="denom">{n(S.ONE_TIME_KEYS)} one-time keys are counted apart.</p>')
    weeks = chart_block("per-week", "Keys per week, the last five weeks", "stats-authors-week", span=6,
                        aside="ISO weeks, Monday first, UTC")
    days = chart_block("per-day", "Keys per day, last 30 days", "stats-authors-day", span=12,
                       aside=f"by <code>created_at</code> day{SEP}{W.day('2026-11-09')} to {W.day(S.DAY)}")
    form = change_block("/stats/authors", authors_form(),
                        periods("/stats/authors", [("day", "period=day&since=2026-11-09&until=2026-12-08", False),
                                                   ("week", "period=week&since=2026-11-02&until=2026-12-06", False),
                                                   ("month", "period=month&since=2025-12&until=2026-12", True)], "one row per"),
                        note="No <code>as_of</code>: these counts keep only their last state.")
    return qpage("stats-authors.html", "/stats/authors", "How many keys signed an event?", "keys",
                 json=AUTHORS_JSON, cli=f"bigbrotr stats {AUTHORS_CLI}",
                 facts=["by <code>created_at</code>", "exact counts", "one-time keys apart"],
                 answer_=authors_answer(), meaning_=AUTHORS_MEANING,
                 main=[months, form],
                 details=[days, weeks, coverage_block(AUTHORS, "Keys", AUTHORS_JSON, so_far=AUTHORS_DEC)], how=AUTHORS_HOW,
                 use_=use("authors", "2025-12..2026-12, period month", covered_slot(S.MONTH_OPEN), AUTHORS_CLI, AUTHORS_JSON,
                          as_of=False, sql_doc="api#sql-recipes"),
                 related_=AUTHORS_RELATED,
                 description=(f"{S.ACTIVE_MONTH:,} keys signed an event in {S.MONTH}; {S.ACTIVE_DAY:,} on {S.DAY}. "
                              f"Data to {S.COMPLETE_TO}."))


# ---------------------------------------------------------------- deletions
DEL5 = {"2025-12": 141_204, "2026-01": 188_330, "2026-02": 176_118, "2026-03": 161_402, "2026-04": 197_884,
        "2026-05": 201_117, "2026-06": 199_406, "2026-07": 204_882, "2026-08": 207_331, "2026-09": 206_118,
        "2026-10": 211_904, "2026-11": 214_330}
DEL62 = {"2025-12": 22, "2026-01": 31, "2026-02": 27, "2026-03": 40, "2026-04": 38, "2026-05": 44, "2026-06": 41,
         "2026-07": 52, "2026-08": 47, "2026-09": 55, "2026-10": 58, "2026-11": 61}
TARGETS = {"id": 3_412_880, "id_not_stored": 1_204_117, "address": 201_334, "vanish": 2_104}
MARKED = {"deleted_by_id": 84_732, "deleted_by_address": 742_580, "vanished": 15_402}


DEL_JSON = "/v1/stats/deletions?since=2025-12&until=2026-11"
DEL_CLI = "deletions --since 2025-12 --until 2026-11"
DEL_MEANING = ("Deletion requests (NIP-09, kind 5) and vanish requests (NIP-62, kind 62) by the month of "
               "<code>created_at</code>, and the current events that they mark.")
DEL_HOW = [
    f"A request is an event of kind {d(5)} or {d(62)}, counted in the month of its <code>created_at</code>. One request "
    "can name many targets, and many requests can name one.",
    "Only the targets of the request's own author count: NIP-09 makes a request for another author's event invalid. "
    "A target whose event is not stored has no known author.",
    "The current events are the latest version of each replaceable event and every other event. A marked event stays "
    "in the record of this installation: a request asks relays to delete, and what each relay did is another question.",
    "The requests are kept per insert day. The targets and the marked events keep only their last state: with "
    "<code>as_of</code> they are not shown.",
    OTHER_HERE,
]
DEL_RELATED = [("Why did events go from relays?", "/stats/gone"), ("How many events were seen?", "/stats/events"),
               ("Which kinds are in use?", "/kinds")]


def diff(now, prev, period):
    """The change of a small count: the difference, with the period before and its value (web.md#conventions)."""
    sign = "+" if now >= prev else "−"
    return f'{d(sign + str(abs(now - prev)))} on {period} <span class="nowrap">({n(prev)})</span>'


def deletions_form(as_of=""):
    return [W.field("since", "Created from", value="2025-12"),
            W.field("until", "Created to", value="2026-11"),
            W.field("month", "Only one", hint="empty: every month"),
            W.field("kinds", "Only these", hint="empty: <code>5</code> deletion and <code>62</code> vanish"),
            as_of_field(as_of)]


NOT_KEPT = "not kept per insert day"


def deletions_answer(as_of=None):
    """as_of: the requests as they were counted to that insert day; the marked events keep only their last state, so
    their figure gives way to the words of the missing value."""
    d5, d62 = (DEL5_THEN, DEL62_THEN) if as_of else (DEL5, DEL62)
    marked = (dict(label="Current events marked", num=W.unknown(NOT_KEPT), lines=["only its last state is kept"]) if as_of else
              dict(label="Current events marked", num=n(sum(MARKED.values())), lines=["by a request of their author", "the last state"]))
    return answer([
        dict(label=f"Deletion requests, {d(S.MONTH)}", num=n(d5[S.MONTH]),
             lines=[W.change(d5[S.MONTH] / d5[PREV] - 1, d(PREV), n(d5[PREV])), f"kind {d(5)}"]),
        dict(label=f"Vanish requests, {d(S.MONTH)}", num=n(d62[S.MONTH]), lines=[diff(d62[S.MONTH], d62[PREV], d(PREV)), f"kind {d(62)}"]),
        marked,
    ], W.src(["bb.kind_day"] + ([] if as_of else ["bb.event"]), json=DEL_JSON + (f"&as_of={as_of}" if as_of else ""),
             when=f"insert day {W.day(as_of)}" if as_of else None,
             sql="SELECT kind, sum(events) AS requests\nFROM bb.kind_day\nWHERE kind IN (5, 62) AND day >= '2026-11-01' AND day < '2026-12-01'\nGROUP BY kind;"))


def deletions_parts():
    targets = W.block(
        "targets", "Targets, by type",
        W.table([C("Type", "key"), C("Targets", "num"), C("Which", "words", k="")],
                [[d(k), n(TARGETS[k]), w] for k, w in [
                    ("id", "the stored event has the request's author"),
                    ("id_not_stored", "no stored event has the id, so its author is not known"),
                    ("address", "the coordinate names the request's author"),
                    ("vanish", "the author")]], form="plain", extra_cls="own", dense=True)
        + W.cap("Totals over the whole record, at its last state."),
        span=6,
        source=W.src(["bb.deletion"], json=DEL_JSON,
                     sql="SELECT tk, uniqExact(target) AS targets\nFROM bb.deletion\nGROUP BY tk;\n"
                         "-- the same-author rule of tk = 'e' joins bb.event_by_id (statistics, deletion)"))
    marked = W.block(
        "marked", "Current events marked",
        W.table([C("Mark", "key"), C("Events", "num")], [[d(k), n(v)] for k, v in MARKED.items()], form="plain", extra_cls="own",
                dense=True)
        + W.cap("Events in the whole record that requests mark: "
                f'<a href="{W.doc("api#sql-recipes")}">SQL recipe 11</a>.'),
        span=6,
        # no bb view holds the marked totals of the current events: the JSON has them, the recipe gives the whole record
        source=W.src(["the current table"], json=DEL_JSON, pg=True))
    return [targets, marked]


def deletions_page():
    chart = chart_block("requests", f"Deletion requests per month", "stats-deletions-month",
                        aside=f"kind {d(5)}{SEP}by <code>created_at</code> month{SEP}{d('2025-12')} to {d(S.MONTH)}",
                        post=W.cap(f"The vanish requests (kind {d(62)}) are a column of the numbers."))
    return qpage("stats-deletions.html", "/stats/deletions", "How many deletion requests are there?", "removal",
                 json=DEL_JSON, cli=f"bigbrotr stats {DEL_CLI}",
                 facts=[f"NIP-09 kind {d(5)}", f"NIP-62 kind {d(62)}", "by <code>created_at</code>"],
                 answer_=deletions_answer(), meaning_=DEL_MEANING,
                 main=[chart, change_block("/stats/deletions", deletions_form(),
                                           periods("/stats/deletions", [("last month", "month=2026-11", False),
                                                                        ("3 months", "since=2026-09&until=2026-11", False),
                                                                        ("12 months", "since=2025-12&until=2026-11", True), ("all", "", False)]))],
                 details=deletions_parts(), how=DEL_HOW,
                 use_=use("deletions", "2025-12..2026-11", "denominator none", DEL_CLI, DEL_JSON,
                          link=f"/stats/deletions?since=2025-12&until=2026-11&as_of={S.COMPLETE_TO}", sql=API["stats-deletions-month"][1]),
                 related_=DEL_RELATED,
                 description=(f"{DEL5[S.MONTH]:,} deletion requests and {DEL62[S.MONTH]} vanish requests in {S.MONTH}. "
                              f"Data to {S.COMPLETE_TO}."))


# the same question as of an earlier insert day: the requests are kept per insert day, the targets and the marked
# events are not (web.md#states, "A part not kept per insert day")
DEL_AS_OF = "2026-12-01"
DEL5_THEN = dict(DEL5, **{"2026-10": 211_820, "2026-11": 213_904})
DEL62_THEN = dict(DEL62, **{"2026-11": 60})


def deletions_as_of_page():
    json = f"{DEL_JSON}&as_of={DEL_AS_OF}"
    note = W.notice("note", f"As of insert day {d(DEL_AS_OF)}: the numbers as they were then",
                    f"Only the requests inserted up to the end of {W.day(DEL_AS_OF)} are counted. The numbers of today: "
                    f"{a('/stats/deletions', 'complete to ' + W.day(S.COMPLETE_TO))}.")
    chart = chart_block("requests", "Deletion requests per month", "stats-deletions-as-of",
                        aside=f"kind {d(5)}{SEP}by <code>created_at</code> month{SEP}cut ins ≤ {d(DEL_AS_OF)}",
                        when=f"insert day {W.day(DEL_AS_OF)}")
    gone = W.block(
        "targets", "Targets and current events marked",
        W.say(f"{W.unknown(NOT_KEPT)}: only its last state is kept. The table of the targets and the marks of the current "
              f"events hold what is true now, so they cannot say what they held on {W.day(DEL_AS_OF)}.")
        + W.more(a("/stats/deletions", "The same page without <code>as_of</code>: the targets and the marked events of today")),
        span=12, source=W.src([], json=json, words="<code>missing</code> names <code>targets</code> and <code>marked</code>"))
    return qpage("stats-deletions-as-of.html", f"/stats/deletions?since=2025-12&until=2026-11&as_of={DEL_AS_OF}",
                 "How many deletion requests are there?", "removal", json=json,
                 cli=f"bigbrotr stats {DEL_CLI} --as-of {DEL_AS_OF}",
                 facts=[f"NIP-09 kind {d(5)}", f"NIP-62 kind {d(62)}"], complete_words=f"as of insert day {W.day(DEL_AS_OF)}",
                 note=note, answer_=deletions_answer(DEL_AS_OF), meaning_=DEL_MEANING,
                 main=[chart, change_block("/stats/deletions", deletions_form(DEL_AS_OF))],
                 details=[gone], how=DEL_HOW,
                 use_=use("deletions", "2025-12..2026-11", "denominator none", DEL_CLI, json, cut_to=DEL_AS_OF,
                          link=f"/stats/deletions?since=2025-12&until=2026-11&as_of={DEL_AS_OF}",
                          sql=API["stats-deletions-as-of"][1]),
                 related_=DEL_RELATED,
                 state="as of an earlier insert day: the requests answer; targets and marked are not kept per insert day",
                 description=f"Deletion and vanish requests per month, as counted to insert day {DEL_AS_OF}.")


# ---------------------------------------------------------------- overlap
TOP6 = ["relay.damus.io", "nos.lol", "relay.primal.net", "relay.nostr.band", "nostr.wine", "relay.snort.social"]
EV6 = [31_204_118, 27_880_442, 24_510_906, 18_512_330, 6_204_330, 4_190_227]   # 2026-11, near the 30-day counts of the list
_I = {(0, 1): 22_104_330, (0, 2): 19_880_204, (0, 3): 15_104_226, (0, 4): 4_902_117, (0, 5): 3_510_118,
      (1, 2): 18_702_441, (1, 3): 14_220_334, (1, 4): 4_410_982, (1, 5): 3_304_402,
      (2, 3): 12_804_117, (2, 4): 4_004_118, (2, 5): 3_002_330,
      (3, 4): 3_904_227, (3, 5): 2_904_118, (4, 5): 1_402_441}


def shared(i, j):
    return _I[(min(i, j), max(i, j))]


# the 30 relays with the most events of the month: the six above, others, and the first of a fleet that copies its
# events to each of its relays (one content group). The shares outside the six are made up, the same at every build.
_OTHERS = ["relay.example.net", "inbox.example.com", "wot.example.net", "groups.example.com", "paid.example.org", "media.example.org",
           "nordic.example.com", "offchain.pub", "asia.example.net", "archive.example.net", "local.example.org", "bridge.example.com",
           "south.example.net", "games.example.org", "dev.example.com", "zap.example.net"]
TOP30 = TOP6 + _OTHERS + [f"r{i:02d}.fleet.example" for i in range(1, 9)]
EV30 = EV6 + [round(4_102_000 - k * 116_300 - (k * k * 731) % 9_000) for k in range(7)] + [2_904_118] + \
    [round(2_871_000 - k * 78_400 - (k * k * 577) % 7_000) for k in range(8)] + [2_210_442 - 1_112 * k for k in range(8)]
assert len(TOP30) == len(EV30) == 30 and EV30 == sorted(EV30, reverse=True)
_ALONE = {"bridge.example.com": .04, "groups.example.com": .09, "games.example.org": .13}      # little of it is elsewhere


def _shares30():
    rnd = random.Random(30)
    pull = [1.0 if h.endswith("fleet.example") else _ALONE.get(h, .35 + .6 * rnd.random()) for h in TOP30]
    out = [[None] * 30 for _ in TOP30]
    for i in range(30):
        for j in range(i + 1, 30):
            if j < 6:
                both = shared(i, j)
            elif i >= 22:
                both = EV30[j] * .997
            else:          # j has fewer events: how much of it is also on i falls with the size of i
                both = EV30[j] * min(pull[i], pull[j]) * (.42 + .5 * EV30[i] / EV30[0]) * (.85 + .3 * rnd.random())
            out[i][j], out[j][i] = both / EV30[i], both / EV30[j]
    return out


OVERLAP = {"relays": TOP30, "sightings": EV30, "window": f"created {S.MONTH}", "share": _shares30()}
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
OVERLAP_SQL = ("SELECT relay_a, relay_b, shared, events_a, events_b, jaccard, a_in_b, b_in_a\nFROM bb.overlap\n"
               "WHERE month = '2026-11-01' AND relay_a != relay_b\nORDER BY shared DESC\nLIMIT 100;")


def code_host(h):
    return f'<span class="d">{esc(h)}</span>'


OVERLAP_JSON = "/v1/stats/overlap?month=2026-11"
OVERLAP_MEANING = ("For two relays and a month: the events seen on both, as a share of the events of each (containment) "
                   "and of the events of either (Jaccard).")
OVERLAP_HOW = [
    "A pair of relays shares an event of the month when both were seen holding it at any time. A in B is the share of "
    "the events of A that B also holds; Jaccard is the shared events over the events of either.",
    f"The table stores the pairs of the {n(STORED)} relays with the most events of the month, the stored set. A pair "
    "outside it says “not in the stored set”; an SQL recipe counts it from the record.",
    "A content group is a set of relays joined by pairs that each hold at least the containment threshold of the "
    "other's events and share at least the least number of events. The two thresholds are fields of the form: a "
    "threshold changes the address, never a stored fact.",
    "One-way containment joins no group: a small relay whose users' clients also write to a large relay is contained "
    "in it with no copy between the two. Partial history coverage also makes a relay look contained: read a pair "
    f"with the {a('/coverage?by=relay&month=2026-11', 'coverage')} of both relays.",
    "Left out: the restricted kinds. Overlap keeps only its last state.",
    OTHER_HERE,
]
OVERLAP_RELATED = [("On how many relays was each event seen?", "/stats/replication"),
                   ("How many relays hold most of the events?", "/stats/relay-cover"),
                   ("Which events are in one group only?", "/stats/on-no-other-group")]
MONTH_LINKS = [(S.MONTH, "month=2026-11", True), ("2026-10", "month=2026-10", False), ("2026-09", "month=2026-09", False)]


def overlap_form(a_="", b_=""):
    return [W.field("month", "Created in", value="2026-11"),
            W.field("group_containment", "A group from", value="0.99", hint="containment both ways"),
            W.field("group_min_shared", "and at least", value="10000", hint="shared events"),
            W.field("relay_a", "One pair: relay", value=a_, hint="wss://…, with relay_b", wide=True),
            W.field("relay_b", "and relay", value=b_, hint="wss://…, with relay_a", wide=True)]


def overlap_answer():
    aib, bia = shared(0, 1) / EV6[0], shared(0, 1) / EV6[1]
    return answer([
        dict(label=f"Distinct content groups, {d(S.MONTH)}", num=n(GROUPS), lines=[f"among the {n(STORED)} relays of the stored set"]),
        dict(label="Groups of more than one relay", num=n(len(GROUPED)), lines=[f"{n(sum(g[1] for g in GROUPED))} relays in them"]),
        dict(label=f"Events of {TOP6[0]} also on {TOP6[1]}", num=W.pct(aib),
             lines=[f"{n(shared(0, 1))} of {n(EV6[0])} events", f"{W.pct(bia)} the other way"]),
    ], W.src(["bb.overlap"], json=OVERLAP_JSON, sql_doc="statistics#overlap"))


def contained_list(i=0):
    """Per relay, the five largest containments as a ranked list: where the events of relay i also are."""
    others = sorted((j for j in range(len(TOP6)) if j != i), key=lambda j: -shared(i, j))[:5]
    rows = [(W.relay("wss://" + TOP6[j]), n(shared(i, j)), shared(i, j) / EV6[i], "") for j in others]
    host = TOP6[i]
    more = SEP.join(a(f"/stats/overlap?month=2026-11&relay_a=wss://{h}", code_host(h)) for h in TOP6[1:4])
    return W.block(
        "contained", f"Where the events of {code_host(host)} also are",
        W.ranked(("Relay", "Shared events", ""), rows)
        + W.cap(f"The share is of the {n(EV6[i])} events of {code_host(host)} in {d(S.MONTH)}: its five largest "
                f"containments. The same list for {more}."),
        aside=f"by <code>created_at</code>, {d(S.MONTH)}", span=8,
        source=W.src(["bb.overlap"], json=f"/v1/stats/overlap?month=2026-11&relay_a=wss://{host}",
                     sql="SELECT relay_b, shared, a_in_b\nFROM bb.overlap\n"
                         f"WHERE month = '2026-11-01' AND relay_a = 'wss://{host}'\nORDER BY a_in_b DESC\nLIMIT 5;"))


def overlap_page():
    form = change_block("/stats/overlap", overlap_form(), periods("/stats/overlap", MONTH_LINKS, "month"),
                        note="No <code>as_of</code>: overlap keeps only its last state.")
    matrix = wide_only(W.block(
        "matrix", f"The {n(30)} relays with the most events, {d(S.MONTH)}",
        W.chart("stats-overlap"),
        aside=f"stored set: the {n(STORED)} relays with the most events of the month", span=12))
    pairs_of = [(TOP6[0], TOP6[1], shared(0, 1), EV6[0], EV6[1]),
                (TOP6[0], TOP6[2], shared(0, 2), EV6[0], EV6[2]),
                ("r01.fleet.example", "r02.fleet.example", 2_208_117, 2_210_442, 2_209_330),
                ("small.relay.example", TOP6[0], 98_204, 98_812, EV6[0]),
                (TOP6[1], TOP6[2], shared(1, 2), EV6[1], EV6[2])]
    rows = [pair_row(*p) for p in sorted(pairs_of, key=lambda p: -p[2])]       # ORDER BY shared DESC, as the SQL says
    rows = [r[:3] + r[5:] for r in rows]                  # the events of each relay are on the page of one pair
    pairs = W.block(
        "pairs", "Pairs",
        tbl(PAIR_COLS[:3] + PAIR_COLS[5:], rows, size="wide", dense=True,
            cap="Jaccard: the shared events over the events of either. A in B: the share of the events of A that B "
                "also holds.")
        + W.more(a("/stats/overlap?month=2026-11&limit=100", "Every pair of the month")),
        source=W.src(["bb.overlap"], json=OVERLAP_JSON, sql=OVERLAP_SQL))
    grows = [[W.relay("wss://" + h), n(k), n(ev)] for h, k, ev in GROUPED]
    groups = W.block(
        "groups", "Content groups of more than one relay",
        tbl([C("First relay of the group", "key"), C("Relays", "num"), C("Events", "num")], grows, dense=True,
            cap=f"Thresholds: containment {d('0.99')} both ways and {n(10_000)} shared events. The other {n(ALONE)} "
                "relays of the stored set are groups of one."),
        source=W.src(["bb.overlap"], json=OVERLAP_JSON, sql_doc="statistics#overlap"))
    return qpage("stats-overlap.html", "/stats/overlap", "Which relays hold the same events?", "spread",
                 json=OVERLAP_JSON, cli="bigbrotr stats overlap --month 2026-11",
                 facts=[d(S.MONTH), "Jaccard and containment per pair", "the last state"],
                 answer_=overlap_answer(), meaning_=OVERLAP_MEANING,
                 main=[contained_list(), form],
                 details=[matrix, pairs, groups], how=OVERLAP_HOW,
                 use_=use("overlap", "2026-11, group_containment 0.99, group_min_shared 10000", "denominator none",
                          "overlap --month 2026-11", OVERLAP_JSON, as_of=False, sql_doc="api#sql-recipes"),
                 related_=OVERLAP_RELATED,
                 description=(f"{S.MONTH}: {GROUPS} distinct content groups among the {STORED:,} relays with the most events. "
                              f"Data to {S.COMPLETE_TO}."))


PAIR_A, PAIR_B = "relay.damus.io", "small.relay.example"
PAIR_QS = f"relay_a=wss://{PAIR_A}&relay_b=wss://{PAIR_B}&since=2026-09&until=2026-11"
PAIR_NOT_STORED = ["2026-09", "2026-10"]          # small.relay.example was outside the 1,000 relays with the most events


def overlap_pair_page():
    """Fields relay_a and relay_b: the stored item of one pair for each month of the filter, with events_a and events_b; a month
    where a relay is outside the stored set has no item, and not_stored names it with SQL recipe 13 (api.md#res-stats)."""
    json = f"/v1/stats/overlap?{PAIR_QS}"
    sh, ea, eb = 98_204, EV6[0], 98_812
    tiles = answer([
        dict(label=f"Shared events, {d(S.MONTH)}", num=n(sh), lines=["seen on both relays"]),
        dict(label=f"Events of {PAIR_B} also on {PAIR_A}", num=W.pct(sh / eb), lines=[f"{n(sh)} of {n(eb)} events"]),
        dict(label=f"Events of {PAIR_A} also on {PAIR_B}", num=W.pct(sh / ea), lines=[f"{n(sh)} of {n(ea)} events"]),
    ], W.src(["bb.overlap"], json=json,
             sql="SELECT month, relay_a, relay_b, shared, events_a, events_b, jaccard, a_in_b, b_in_a\n"
                 "FROM bb.overlap\nWHERE month >= '2026-09-01' AND month <= '2026-11-01'\n"
                 f"  AND relay_a = 'wss://{PAIR_A}' AND relay_b = 'wss://{PAIR_B}'\nORDER BY month;"))
    stored = W.block(
        "pair", f"The pair, {d(S.MONTH)}",
        tbl(PAIR_COLS, [pair_row(PAIR_A, PAIR_B, sh, ea, eb)], size="wide", dense=True,
            cap="The stored item of the pair; no count runs for it."),
        span=8, source=W.src(["bb.overlap"], json=json, sql_doc="statistics#overlap"))
    missing = W.block(
        "not-stored", "Months with no stored item",
        W.say(" and ".join(d(m) for m in PAIR_NOT_STORED) + f": <b>not in the stored set</b>. {code_host(PAIR_B)} was "
              f"not among the {n(STORED)} relays with the most events of the month, so the table has no pair for it. "
              f"<a href=\"{W.doc('api#sql-recipes')}\">SQL recipe 13</a> counts the pair from the record."),
        span=12, source=W.src([], json=json, words="<code>not_stored</code> of the document"))
    form = change_block("/stats/overlap", [W.field("since", "Created from", value="2026-09"), W.field("until", "Created to", value="2026-11"),
                                           *overlap_form(f"wss://{PAIR_A}", f"wss://{PAIR_B}")[3:]],
                        note="No <code>as_of</code>: overlap keeps only its last state.")
    return qpage("stats-overlap-pair.html", f"/stats/overlap?{PAIR_QS}", "Which relays hold the same events?", "spread",
                 json=json, cli=f"bigbrotr stats overlap --since 2026-09 --until 2026-11 --relay-a wss://{PAIR_A} --relay-b wss://{PAIR_B}",
                 facts=["one pair", f"{d('2026-09')} to {d(S.MONTH)}", "the last state"],
                 answer_=tiles, meaning_=OVERLAP_MEANING, main=[stored, form], details=[missing], how=OVERLAP_HOW,
                 use_=use("overlap", f"2026-09..2026-11, relay_a wss://{PAIR_A}, relay_b wss://{PAIR_B}", "denominator none",
                          f"overlap --since 2026-09 --until 2026-11 --relay-a wss://{PAIR_A} --relay-b wss://{PAIR_B}", json, as_of=False,
                          sql_doc="api#sql-recipes"),
                 related_=OVERLAP_RELATED,
                 state="one pair (relay_a and relay_b): the stored item, and the months not in the stored set",
                 description=f"The events that {PAIR_A} and {PAIR_B} both held, {S.MONTH}. Data to {S.COMPLETE_TO}.")


# ---------------------------------------------------------------- delay
# first live arrivals of kind 1 by the bucket of their delay after created_at (delay_first); the buckets double
DELAY = [("before `created_at`", 48_117), ("< 2 s", 9_904_226), ("2 to 4 s", 1_822_409), ("4 to 8 s", 904_118),
         ("8 to 16 s", 512_330), ("16 to 32 s", 201_227), ("32 to 64 s", 148_114), ("64 to 128 s", 91_204),
         ("128 to 256 s", 68_330), ("256 to 512 s", 52_117), ("512 to 1,024 s", 41_230), ("1,024 to 3,600 s", 58_558),
         ("3,600 s or more", 352_138)]
LIVE1 = sum(v for _, v in DELAY)                # 14,204,118: the notes with a live arrival (the home says 14.2 M)
LATE = {"unclassified": 114_327, "sync": 204_330, "backdated": 33_481}
LATE_TOTAL = sum(LATE.values())
assert LATE_TOTAL == DELAY[-1][1]               # late is the last bucket: 3,600 s or more


def _bucket(p):
    """The bucket of the nearest-rank percentile p: the summary of the document gives it (bb.delay_summary)."""
    cum = 0
    for label, v in DELAY:
        cum += v
        if cum >= p * LIVE1:
            return label


def _split(total, weights):
    """A total in parts by weights, to the event."""
    out = [int(total * w / sum(weights)) for w in weights]
    out[0] += total - sum(out)
    return out


# The buckets of the document: they double to the longest delay of the month (38 days), each split by `late`. Under 2 s
# is one column (client clocks have whole seconds). The bucket of 2,048 to 4,096 s holds the hour where late starts.
_TO_HOUR = _split(DELAY[-2][1], [36, 22])
_EDGES = [(2 ** i, 2 ** (i + 1)) for i in range(11, 22)]
_W = {"sync": [4, 9, 14, 22, 31, 40, 38, 30, 22, 12, 4], "backdated": [6, 5, 5, 4, 5, 6, 5, 4, 3, 2, 1],
      "unclassified": [22, 20, 16, 13, 11, 9, 8, 6, 5, 3, 1]}
_LATE = {k: _split(LATE[k], w) for k, w in _W.items()}
DELAY_BUCKETS = ([(None, 0, [DELAY[0][1], 0, 0, 0]), (0, 2, [DELAY[1][1], 0, 0, 0])]
                 + [(2 ** i, 2 ** (i + 1), [v, 0, 0, 0]) for i, (_, v) in enumerate(DELAY[2:-2], 1)]
                 + [(1024, 2048, [_TO_HOUR[0], 0, 0, 0])]
                 + [(lo, hi, [_TO_HOUR[1] if lo == 2048 else 0, *[_LATE[k][i] for k in ("sync", "backdated", "unclassified")]])
                    for i, (lo, hi) in enumerate(_EDGES)])
assert sum(sum(v) for _, _, v in DELAY_BUCKETS) == LIVE1


def delay_label(lo, hi):
    return "before `created_at`" if lo is None else "< 2 s" if lo == 0 else f"{lo:,} to {hi:,} s"


P50, P95 = _bucket(.5), _bucket(.95)
assert (P50, P95) == ("< 2 s", "32 to 64 s")
DELAY_KINDS = [(1, "text note", LIVE1, DELAY[1][1], LATE_TOTAL, DELAY[0][1]),
               (7, "reaction", 22_801_330, 17_904_226, 402_117, 61_904),
               (6, "repost", 2_011_448, 1_402_880, 98_330, 4_117),
               (9735, "zap receipt", 1_440_226, 1_301_884, 8_204, 2_330),
               (0, "metadata", 698_117, 402_331, 61_204, 1_904),
               (3, "follows", 352_904, 240_117, 22_881, 702)]
DELAY_JSON = "/v1/stats/delay?month=2026-11&kinds=1"
DELAY_CLI = "delay --month 2026-11 --kinds 1"
DELAY_MEANING = ("For each event with a live arrival: the time from its <code>created_at</code> to its first live "
                 f"arrival at this host, by kind, kind {d(1059)} left out.")
DELAY_HOW = [
    "A delay is the first live sighting of an event minus its <code>created_at</code>. Only a live arrival has an "
    "arrival time: an event that came by history has none and is not counted.",
    f"<code>created_at</code> has whole seconds and client clocks differ by seconds, so every delay under {q(2, 's')} "
    f"is one bucket, “{q('< 2', 's')}”. An event that arrived before its <code>created_at</code> is dated in the future "
    "of its arrival.",
    f"Late is a first live arrival {q(1, 'h')} or more after <code>created_at</code>. Its classes: <code>sync</code>, the "
    f"relay sent at least {n(20)} late events in the same minute; <code>backdated</code>, a history session of another "
    "relay covered its time before it arrived anywhere, without it; <code>unclassified</code>, the rest. A class is "
    "not a judgement of the author.",
    f"Left out: kind {d(1059)}. NIP-59 sets the <code>created_at</code> of a gift wrap up to two days in the past, so "
    "its delay says nothing.",
    "The times are measured at this host, on the relays it holds live sockets to: another host sees other delays.",
]
DELAY_RELATED = [("Which relays deliver first?", "/stats/first-arrival"), ("On how many relays was each event seen?", "/stats/replication"),
                 ("How many events were seen?", "/stats/events")]


def delay_answer(month=S.MONTH):
    return W.provisional("I2") + answer([
        dict(label=f"First live arrival of a note, {d(month)}", num=f'<span class="unit">under&nbsp;</span>{q(2, "s")}',
             lines=["for half of the notes", "after <code>created_at</code>"]),
        dict(label="For 95 % of the notes", num=f'<span class="unit">within&nbsp;</span>{q(64, "s")}',
             lines=[f"the bucket {rng('32 to 64', 's')}"]),
        dict(label="Notes with a live arrival", num=W.big(LIVE1),
             lines=[f"{n(LIVE1)} of {n(KIND1)} notes", f"{W.pct(LIVE1 / KIND1)}: the others came by history"]),
        dict(label=f"Late, {q(1, 'h')} or more", num=W.pct(LATE_TOTAL / LIVE1), lines=[f"{n(LATE_TOTAL)} first live arrivals"]),
    ], W.src(["bb.delay_summary"], json=DELAY_JSON,
             sql="SELECT events, events_live, p50_from_s, p50_to_s, p95_from_s, p95_to_s\nFROM bb.delay_summary\n"
                 "WHERE month = '2026-11-01' AND kind = 1;"))


def delay_late():
    return W.block(
        "late", "Late first live arrivals, by class",
        tbl([C("Class", "key"), C("Events", "num"), C("Share of the late", "num", k="share")],
            [[d(k), n(LATE[k]), W.pct(LATE[k] / LATE_TOTAL)] for k in ("sync", "backdated", "unclassified")], dense=True,
            cap=f"{n(LATE_TOTAL)} first live arrivals of kind {d(1)}, {q(1, 'h')} or more after <code>created_at</code>."),
        span=5,
        source=W.src(["bb.delay_first"], json=DELAY_JSON,
                     sql="SELECT late, sum(events) AS events\nFROM bb.delay_first\nWHERE month = '2026-11-01' AND kind = 1 AND "
                         "late != 'no'\nGROUP BY late;"))


def delay_kinds():
    rows = [[a(f"/kinds/{k}", d(k)), nm, n(v), a(f"/stats/delay?month=2026-11&kinds={k}", W.pct(u2 / v)), n(lt), n(bf)]
            for k, nm, v, u2, lt, bf in DELAY_KINDS]
    return W.block(
        "by-kind", f"By kind, {d(S.MONTH)}",
        tbl([C("Kind", "key"), C("Name", "words", k="name"), C("First live arrivals", "num", k="live"),
             C("Under&nbsp;2&nbsp;s", "num", k="under 2 s"), C("Late", "num"), C("Before <code>created_at</code>", "num", k="before")], rows,
            size="mid", dense=True),
        span=7,
        source=W.src(["bb.delay_first"], json="/v1/stats/delay?month=2026-11",
                     sql="SELECT kind, sum(events) AS events, sumIf(events, to_s <= 2 AND from_s >= 0) AS under_2_s,\n"
                         "       sumIf(events, late != 'no') AS late, sumIf(events, from_s IS NULL) AS before\nFROM bb.delay_first\n"
                         "WHERE month = '2026-11-01'\nGROUP BY kind\nORDER BY events DESC;"))


def delay_page():
    chart = chart_block("hist", "Notes by the time from <code>created_at</code> to the first live arrival", "stats-delay",
                        denom=f"{n(LIVE1)} of the {n(KIND1)} notes of {d(S.MONTH)} had a live arrival at this host",
                        aside=f"kind {d(1)}{SEP}by <code>created_at</code>, {d(S.MONTH)}")
    form = change_block("/stats/delay", delay_form(), periods("/stats/delay", [(w, qs + "&kinds=1", c) for w, qs, c in MONTH_LINKS], "month"))
    return qpage("stats-delay.html", "/stats/delay", "How fast does an event arrive?", "speed",
                 json=DELAY_JSON, cli=f"bigbrotr stats {DELAY_CLI}",
                 facts=[f"kind {d(1)}", d(S.MONTH), "live arrivals at this host only"],
                 answer_=delay_answer(), meaning_=DELAY_MEANING, main=[chart, form],
                 details=[delay_kinds(), delay_late()], how=DELAY_HOW, how_more=HOW_MORE,
                 use_=use("delay", "2026-11, kinds 1", "denominator none", DELAY_CLI, DELAY_JSON,
                          link=f"/stats/delay?month=2026-11&kinds=1&as_of={S.COMPLETE_TO}", sql=API["stats-delay"][1]),
                 related_=DELAY_RELATED,
                 description=(f"Kind 1, {S.MONTH}: half of the notes arrived live under 2 s after created_at, 95 % within "
                              f"64 s. Data to {S.COMPLETE_TO}."))


# ---------------------------------------------------------------- the index: the questions by theme
# The index reads one document, GET /v1/stats: the list of the questions, each with its name, `meaning`, `theme`,
# `now` (the answer now) and its state. A row: the theme, the address of its page, the question in words, the answer
# now, the name of its small series of 13 months (or None), its change on the month before (or ""), and the question
# number of the statistics plan when its document is one of that plan (the row is marked "fields provisional").
ONE13 = [None, None, 0.329, 0.326, None, 0.322, 0.321, 0.319, 0.318, 0.317, 0.316, 0.314, REPL[0][3] / KIND1]
DEL13 = [None] + [None if S.low_coverage(m) else DEL5[m] for m in FULL]
NOT_COLLECTED = W.MONITOR                               # the words of web.md#states for a monitor-only installation


def points(now, prev, period=PREV):
    """The change of a share: the difference in points of percent, with the value before."""
    up = now >= prev
    sign = W.signs.use("arrow-up" if up else "arrow-down", "ink") + f'<span class="sr">{"up" if up else "down"} </span>'
    return f'<span class="chg">{sign}{q(f"{abs(now - prev) * 100:.1f}", "points")}</span>'


def catalogue():
    m, day = d(S.MONTH), W.day(S.DAY)
    ev, keys = S.EVENTS_MONTH, AUTHORS
    us, de = S.COUNTRIES[0], S.COUNTRIES[1]
    tor = dict((x[0], x[1]) for x in S.NETWORKS)["tor"]
    return [
        ("size", "/stats/events", "How many events were seen?", f"{n(ev[S.MONTH])} in {m}; {n(LAST_DAY)} on {day}",
         "stats-spark-events", W.change(ev[S.MONTH] / ev[PREV] - 1), None),
        ("size", "/stats/summary", "The headline numbers over time", f"{n(6)} numbers, each month since {d('2026-01')}", None, "", "q-108"),
        ("size", "/stats/events?group=family", "Which kinds of event, by NIP and family?",
         f"reactions {W.pct(H.FAMILIES[0][2] / CM['events'])}{SEP}notes {W.pct(H.FAMILIES[1][2] / CM['events'])} ({m})", None, "", "q-109"),
        ("keys", "/stats/authors", "How many keys signed an event?",
         f"{n(keys[S.MONTH])} in {m}; {n(S.ACTIVE_DAY)} on {day}; one-time keys apart", "stats-spark-keys",
         W.change(keys[S.MONTH] / keys[PREV] - 1), None),
        ("keys", "/stats/authors-per-kind", "How many keys use each kind?",
         f"kind {d(1)}: {n(212_400)} keys{SEP}kind {d(7)}: {n(301_118)} keys ({m})", None, "", "q-110"),
        ("keys", "/stats/cohorts", "Do keys come back?",
         f"{n(38_100)} new keys in {m}; {W.pct(0.612)} of the keys of {d(PREV)} signed again", None, "", "q-111"),
        ("relays", "/stats/relay-census", "How many relays answer, over time?",
         f"{n(H.UP30[-1])} relays answered on {day}; {n(H.UP30[-8])} a week before", None, "", "q-120"),
        ("relays", "/stats/retention", "How long do relays keep events?",
         f"of {n(1_204)} relays audited, {n(212)} return nothing older than {q(90, 'd')}", None, "", "q-119"),
        ("relays", "/map", "Where do the relays answer from?",
         f"{n(us[2])} in {d(us[0])}{SEP}{n(de[2])} in {d(de[0])}{SEP}{n(tor)} on Tor", None, "", None),
        ("spread", "/stats/replication", "On how many relays was each event seen?",
         f"kind {d(1)}, {m}: the median note on {rng('3 to 5')}; {W.pct(REPL[0][3] / KIND1)} on one relay only",
         "stats-spark-one", points(REPL[0][3] / KIND1, 0.314), None),
        ("spread", "/stats/relay-cover", "How many relays hold most of the events?",
         f"{n(5)} relays hold half of the events{SEP}{n(41)} hold {W.pct(0.9, 0)} ({m})", None, "", "q-112"),
        ("spread", "/stats/overlap", "Which relays hold the same events?",
         f"{n(GROUPS)} distinct content groups among the {n(STORED)} relays of the stored set ({m})", None, "", None),
        ("spread", "/stats/on-no-other-group", "Which events are in one group only?",
         f"on one host only {W.pct(0.021)}{SEP}on one network only {W.pct(0.004)} ({m})", None, "", "q-114"),
        ("spread", "/stats/relays-per-author", "On how many relays is each author?",
         f"the median author on {n(4)} relays; {W.pct(0.182)} of the authors on one relay", None, "", "q-113"),
        ("spread", "/stats/concentration", "How concentrated are the relays?",
         f"the {n(10)} largest relays hold {W.pct(0.614)} of the sightings of {m}", None, "", "q-115"),
        ("speed", "/stats/delay", "How fast does an event arrive?",
         f"kind {d(1)}, {m}: under {q(2, 's')} for half of the notes; {W.pct(0.95, 0)} within {q(64, 's')}", None, "", None),
        ("speed", "/stats/first-arrival", "Which relays deliver first?",
         f"{W.relay(S.RELAY)} first for {W.pct(0.121)} of the new events ({m})", None, "", "q-117"),
        ("removal", "/stats/deletions", "How many deletion requests are there?",
         f"{n(DEL5[S.MONTH])} deletion and {n(DEL62[S.MONTH])} vanish requests in {m}", "stats-spark-deletions",
         W.change(DEL5[S.MONTH] / DEL5[PREV] - 1), None),
        ("removal", "/stats/gone", "Why did events go from relays?",
         f"{m}: {W.pct(0.000011)} with no cause in the record, of {n(310_000_000)} ids asked again", "stats-spark-gone", "", "q-118"),
        ("outbox", "/stats/relay-lists", "Which relays do authors declare?",
         f"{n(214_880)} relay lists stored; the median list names {n(4)} relays", None, "", "q-116"),
        ("protocol", "/kinds", "Which kinds are in use?",
         f"{n(len(KINDS) + OTHER_KINDS)} kinds seen in {m}; kind {d(7)} is {W.pct(KINDS[0][2] / CM['events'])} of the events", None, "", None),
    ]


CENSUS_ROWS = ("/stats/relay-census", "/map")           # the questions that the census answers alone
INDEX = (len(catalogue()), len({r[0] for r in catalogue()}))
assert INDEX == S.STATS_INDEX, INDEX


def index_rows(rows, state=None):
    """The rows of one theme. state "monitor": the questions of collected data say why they have no answer; "first":
    no question has an answer yet."""
    out = []
    for theme, path, question, now, spark, chg, qn in rows:
        if state == "first" or (state == "monitor" and path not in CENSUS_ROWS):
            why = NOT_COLLECTED if state == "monitor" else "no complete insert day yet"
            now, spark, chg = W.unknown(why), None, ""
        link = (W.provisional(qn) if qn else "") + a(path, question)
        out.append([link, now, W.chart(spark) if spark else "", chg])
    return out


QCOLS = [C("Question", "key", cls="w"), C("The answer now", "words", k="", br=True),
         C("13 months", "val", k="13 months", cls="spark"), C(f"Change on {PREV}", "val", k=f"change on {PREV}")]


def theme_links(themes):
    return ('<nav class="themes" aria-label="Themes">'
            + "".join(f'<a href="#{t}">{THEME[t]}</a>' for t in themes) + "</nav>")


def index_body(rows, state=None, head_words=None, note=""):
    """The catalogue: the head with the counts and "complete to", the links to the themes, then one table of the
    questions with a group of rows per theme (the anchor of a theme is its first row), and the one source line of the
    page: it reads one document."""
    themes = [t for t, _ in THEMES if any(r[0] == t for r in rows)]
    body = []
    for t in themes:
        body.append({"id": t, "cls": "grp", "tdcls": "grp", "span": f"<h3>{THEME[t]}</h3>"})
        body += index_rows([r for r in rows if r[0] == t], state)
    head_ = W.title("Statistics", json="/v1/stats", sub=[head_words or f"complete to {W.day(S.COMPLETE_TO)}"])
    src = W.src([], json="/v1/stats", words="one document: the list of the questions, each with its answer now",
                sql="SELECT tbl, done_ins, state\nFROM bb.derived_state\nORDER BY tbl;")
    block = W.block("questions", f"{n(len(rows))} questions in {n(len(themes))} themes",
                    W.table(QCOLS, body, size="mid", extra_cls="qs"), source=src)
    return head_ + theme_links(themes) + note + block


INDEX_DESCRIPTION = (f"{INDEX[0]} questions about the Nostr network in {INDEX[1]} themes, each with its answer now, as "
                     f"{S.IDENTITY_NAME} sees it. Data to {S.COMPLETE_TO}.")


def index_page():
    return W.Page("stats.html", "/stats", "Statistics", index_body(catalogue()), place="Statistics", json="/v1/stats",
                  cli="bigbrotr stats", operator=False, public=True, description=INDEX_DESCRIPTION)


# ---------------------------------------------------------------- states
BEHIND_TO = "2026-12-04"
# the denominators at that cut: 3 relays were first read after 12-04, so both months count 1,479 collected relays
BEHIND_COV = {S.MONTH: (1479, 1291, 0.91), S.MONTH_OPEN: (1479, 1236, 0.90)}


def behind_page():
    lag = q(4, "days")
    json = "/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08"
    cli = "events --period day --since 2026-11-09 --until 2026-12-08"
    note = W.notice("warn", f"Statistics are behind: complete to {d(BEHIND_TO)}",
                    f"The statistics job has not finished an insert day since {d(BEHIND_TO)}, {lag} behind the last closed "
                    f"insert day {W.day(S.DAY)} (alert <code>DerivedLag</code>, since {W.at('2026-12-06 00:30Z')}). "
                    "Events still arrive and are stored; the days after "
                    f"{d(BEHIND_TO)} are not counted yet: the chart shows them hatched, never as a drop.",
                    ways=["bigbrotr status", "docker compose ps maintain"])
    last = BEHIND_DAYS["values"][[x.strftime("%Y-%m-%d") for x in BEHIND_DAYS["days"]].index(BEHIND_TO)]
    tiles = answer([
        dict(label=f"Events seen, {d(S.MONTH)}", num=W.big(S.EVENTS_MONTH[S.MONTH] - 180_402),
             lines=[f"as counted to insert day {W.day(BEHIND_TO)}", "the month can still grow"]),
        dict(label=f"Events seen, {W.day(BEHIND_TO)}", num=n(last), lines=["the last day counted"]),
        dict(label=f"Events seen, {W.day('2026-12-05')} to {W.day(S.DAY)}", num=W.unknown("not counted yet"),
             lines=["they appear when the job catches up"]),
    ], W.src(["bb.kind_day"], json=json, sql=API["stats-behind-day"][1]))
    days = chart_block("per-day", "Events per day, last 30 days", "stats-behind-day", span=8,
                       denom=(f"{n(BEHIND_COV[S.MONTH][1])} of {n(BEHIND_COV[S.MONTH][0])} collected relays "
                              f"{a('/coverage', 'covered')} {d(S.MONTH)} at this cut; {d(S.MONTH_OPEN)} so far: "
                              f"{n(BEHIND_COV[S.MONTH_OPEN][1])} of {n(BEHIND_COV[S.MONTH_OPEN][0])}"),
                       aside=f"by <code>created_at</code> day{SEP}complete to {d(BEHIND_TO)}{SEP}{lag} behind")
    return qpage("stats-events-behind.html", "/stats/events", "How many events were seen?", "size", json=json,
                 cli=f"bigbrotr stats {cli}", facts=["by <code>created_at</code>", f"{lag} behind"], complete=BEHIND_TO,
                 note=note, answer_=tiles, meaning_=EVENTS_MEANING,
                 main=[days, change_block("/stats/events", events_form("day", "2026-11-09", "2026-12-08", complete=BEHIND_TO),
                                          events_periods("last month"))],
                 how=EVENTS_HOW,
                 use_=use("events", "2026-11-09..2026-12-08, period day", covered_slot(S.MONTH_OPEN, BEHIND_COV), cli, json,
                          cut_to=BEHIND_TO, link=f"{json.replace('/v1', '')}&as_of={BEHIND_TO}", sql=API["stats-behind-day"][1]),
                 related_=EVENTS_RELATED, public=False, verdict="warn", state="statistics behind (DerivedLag)")


PROV_MONTHS = ["2026-01", "2026-02", "2026-03", "2026-04", "2026-05", "2026-06", "2026-07", "2026-08", "2026-09",
               "2026-10", "2026-11"]
PROV_LIVE = {"2026-01": 8_904_220, "2026-04": 10_210_118, "2026-05": 10_880_402, "2026-06": 11_402_330, "2026-07": 12_104_117, "2026-08": 12_611_904, "2026-09": 12_880_412,
             "2026-10": 13_410_226, "2026-11": LIVE1}


def provenance_page():
    json = "/v1/stats/delay?since=2026-01&until=2026-11&kinds=1"
    cli = "delay --since 2026-01 --until 2026-11 --kinds 1"
    note = W.notice("note", "Provenance recorded for 9 of 11 months",
                    f"Provenance was <code>all</code> from {W.day('2026-01-02')}, <code>off</code> from {W.day('2026-02-01')} "
                    f"to {W.day('2026-03-31')}, and is <code>all</code> again from {W.day('2026-04-01')}. A delay needs a "
                    "live sighting, so the two months in between are not recorded: they are hatched, never drawn as zero. Turning provenance on records sightings "
                    "from then on; it cannot bring back the past.",
                    ways=["bigbrotr config check"])
    chart = chart_block("per-month", "Notes with a live arrival per month", "stats-delay-provenance",
                        denom=(f"{n(sum(PROV_LIVE.values()))} first live arrivals of kind {d(1)} in the months with "
                               f"provenance: recorded for {d(9)} of {d(11)} months"),
                        aside=f"kind {d(1)}{SEP}by <code>created_at</code> month{SEP}{d('2026-01')} to {d(S.MONTH)}")
    return qpage("stats-delay-provenance.html", "/stats/delay", "How fast does an event arrive?", "speed", json=json,
                 cli=f"bigbrotr stats {cli}", facts=[f"kind {d(1)}", f"{d('2026-01')} to {d(S.MONTH)}", "live arrivals at this host only"],
                 note=note, answer_=delay_answer(), meaning_=DELAY_MEANING,
                 main=[chart, change_block("/stats/delay", delay_form("", "2026-01", "2026-11"))], how=DELAY_HOW,
                 use_=use("delay", "2026-01..2026-11, kinds 1", "denominator none", cli, json,
                          link=f"/stats/delay?since=2026-01&until=2026-11&kinds=1&as_of={S.COMPLETE_TO}",
                          sql=API["stats-delay-provenance"][1]),
                 related_=DELAY_RELATED, public=False, state="provenance off, then on")


LIST = [("1 relay", 1_402_118), ("2 relays", 880_442), ("3 to 5", 1_204_330), ("6 to 12", 611_904)]
LIST_N = 12
LIST_TOTAL = sum(v for _, v in LIST)


def list_page():
    note = W.notice("note", f"This installation collects a list of {n(LIST_N)} relays",
                    "Every count is of the relays of the list, not of the network: an event seen on one relay of the "
                    "list may be on many relays outside it.",
                    ways=["bigbrotr relay list"])
    tiles = answer([
        dict(label=f"Notes, {d(S.MONTH)}", num=n(LIST_TOTAL), lines=[f"kind {d(1)}, by <code>created_at</code>"]),
        dict(label="On one relay of the list only", num=W.pct(LIST[0][1] / LIST_TOTAL), lines=[f"{n(LIST[0][1])} notes"]),
        dict(label="The median note", num=rng("2"), lines=[f"of the {n(LIST_N)} relays this installation collects"]),
    ], W.src(["bb.replication_summary"], json=REPL_JSON,
             sql="SELECT events, relays_p50, one_relay, one_relay_share\nFROM bb.replication_summary\n"
                 "WHERE month = '2026-11-01' AND kind = 1;"))
    chart = chart_block("hist", f"Notes by the number of relays seen holding them, of the {n(LIST_N)} relays this installation collects",
                        "stats-replication-list",
                        denom=(f"{n(11)} of the {n(LIST_N)} collected relays {a('/coverage', 'covered')} {d(S.MONTH)} for "
                               f"<span class=\"nowrap\">kind {d(1)}</span>. A relay outside the list: not collected"),
                        aside=f"kind {d(1)}{SEP}by <code>created_at</code>, {d(S.MONTH)}")
    return qpage("stats-replication-list.html", "/stats/replication", "On how many relays was each event seen?", "spread",
                 json=REPL_JSON, cli=f"bigbrotr stats {REPL_CLI}",
                 facts=[f"kind {d(1)}", d(S.MONTH), "count by <code>seen_at_any_time</code>"],
                 note=note, answer_=W.provisional("I1") + tiles, meaning_=REPL_MEANING,
                 main=[chart, change_block("/stats/replication", replication_form(), periods("/stats/replication", REPL_PERIODS, "month"))],
                 how=REPL_HOW,
                 use_=use("replication", "2026-11, kinds 1", "relays covered 11 of 12", REPL_CLI, REPL_JSON, config="7d20c9b1e4a6",
                          link=f"/stats/replication?month=2026-11&kinds=1&as_of={S.COMPLETE_TO}", sql=API["stats-replication-list"][1]),
                 related_=REPL_RELATED, public=False, state="a relay list in place of the registry")


GOOD_AT = "2026-12-09 08:31:02Z"       # the last good state of replication, before the rebuild
GOOD_AT_DT = datetime(2026, 12, 9, 8, 31, 2, tzinfo=UTC)


def rebuilding_page():
    note = W.notice("note", f"Rebuilding since {W.at('2026-12-09 08:31Z')}; numbers as of {W.day(S.COMPLETE_TO)}",
                    f"The replication table is being rebuilt after a reload of the relay map (map {d(14)} to {d(15)}). "
                    f"Until the rebuild ends, this page reads the last good state: complete to {W.day(S.COMPLETE_TO)}, "
                    f"built with map {d(14)}. The counts below do not yet use map {d(15)}.",
                    ways=["bigbrotr status"])
    chart = chart_block("hist", "Notes by the number of relays seen holding them", "stats-replication-rebuilding",
                        denom=denom(S.MONTH, 1, COV_KIND[1]) + f". Relays are counted with map {d(14)}",
                        aside=f"kind {d(1)}{SEP}by <code>created_at</code>, {d(S.MONTH)}", when=W.at(GOOD_AT))
    page = qpage("stats-replication-rebuilding.html", "/stats/replication", "On how many relays was each event seen?", "spread",
                 json=REPL_JSON, cli=f"bigbrotr stats {REPL_CLI}",      # the header keeps as_of_ms; no alert fires
                 facts=[f"kind {d(1)}", d(S.MONTH), "count by <code>seen_at_any_time</code>", "rebuilding"],
                 note=note, answer_=W.provisional("I1") + repl_answer(), meaning_=REPL_MEANING,
                 main=[chart, change_block("/stats/replication", replication_form(), periods("/stats/replication", REPL_PERIODS, "month"))],
                 how=REPL_HOW,
                 use_=use("replication", "2026-11, kinds 1", f"relays covered {COV_KIND[1]:,} of {CM['relays_collected']:,}",
                          REPL_CLI, REPL_JSON, link=f"/stats/replication?month=2026-11&kinds=1&as_of={S.COMPLETE_TO}",
                          sql=API["stats-replication"][1]),
                 related_=REPL_RELATED, public=False, state="a table that is being rebuilt")
    # every number here is the last good state: its source lines say the time of that state
    page.body = page.body.replace(f"as of {W.asof()}", f"as of {W.at(GOOD_AT)}")
    return page


def monitor_page():
    note = W.notice("note", "Not collected: this installation runs only the census",
                    "It checks relays and measures their health; it asks no relay for events, so no statistic of "
                    f"events, keys or replication exists here. The relay pages ({a('/relays', 'relays')}) have "
                    "the checks and the health. To count events, the installation needs the collect role.",
                    ways=W.MONITOR_WAYS)
    return W.Page("stats-monitor-only.html", "/stats", "Statistics",
                  index_body(catalogue(), "monitor", head_words="events are not collected", note=note), place="Statistics",
                  json="/v1/stats", cli="bigbrotr stats", disabled=W.MONITOR_OFF, state="monitor only")


def first_start_page():
    note = W.notice("note", "No statistics yet",
                    f"The statistics job counts closed insert days. The first one is {W.day('2026-12-09')}; the job "
                    f"closes it at about {W.at('2026-12-10 00:30Z')}. Until then no count is complete, so none is "
                    "shown, not even a zero.",
                    f"Events are already stored: {a('/events', 'the event list')} shows them as they arrive.",
                    ways=["bigbrotr status"])
    body = index_body(catalogue(), "first", head_words="no complete insert day yet", note=note)
    return W.Page("stats-first-start.html", "/stats", "Statistics", body.replace(f"as of {W.asof()}", f"as of {W.at('2026-12-09 10:41:30Z')}"),
                  place="Statistics", json="/v1/stats", cli="bigbrotr stats", as_of=W.at("2026-12-09 10:41:30Z"),
                  state="before the first complete insert day")


AS_OF_DAY = "2026-12-01"
# the same months with insert days up to 2026-12-01 only: late rows of history had not arrived yet
EVENTS_THEN = {m: v for m, v in S.EVENTS_MONTH.items()}
EVENTS_THEN.update({"2026-09": 54_388_204, "2026-10": 55_802_117, "2026-11": 55_904_330})
COV_THEN = (CM["relays_collected"] - 6, 1287, 0.90)   # 2026-11 at that cut, computed again from the sessions that had ended
# every month at that cut: relays_collected(M) counts the relays read from the start of M to the cut, so the 6 relays
# first read after 2026-12-01 leave every month; a month already closed keeps its covered relays
COV_AT_CUT = {m: (c - 6, cov, w) for m, (c, cov, w) in COV.items()} | {S.MONTH: COV_THEN}


def as_of_page():
    json = f"/v1/stats/events?period=month&since=2025-12&until=2026-11&as_of={AS_OF_DAY}"
    cli = "events --period month --since 2025-12 --until 2026-11"
    note = W.notice("note", f"As of insert day {d(AS_OF_DAY)}: the numbers as they were then",
                    f"Only rows inserted up to the end of {W.day(AS_OF_DAY)} are counted, and the denominators are "
                    "computed again from the sessions that had ended by then. Rows that arrived later, mostly history, "
                    f"are in the numbers of today: {a('/stats/events', 'complete to ' + W.day(S.COMPLETE_TO))}.")
    months = chart_block("per-month", "Events per month", "stats-events-as-of",
                         denom=(f"{n(COV_THEN[1])} of {n(COV_THEN[0])} collected relays {a('/coverage', 'covered')} "
                                f"{d(S.MONTH)} at that cut"),
                         aside=f"by <code>created_at</code> month{SEP}cut ins ≤ {d(AS_OF_DAY)}", when=f"insert day {W.day(AS_OF_DAY)}")
    cover = coverage_block(EVENTS_THEN, "Events", json, cov=COV_AT_CUT, when=f"insert day {W.day(AS_OF_DAY)}", span=12)
    return qpage("stats-events-as-of.html", "/stats/events", "How many events were seen?", "size", json=json,
                 cli=f"bigbrotr stats {cli} --as-of {AS_OF_DAY}",
                 facts=["by <code>created_at</code>", f"{d('2025-12')} to {d(S.MONTH)}"],
                 complete_words=f"as of insert day {W.day(AS_OF_DAY)}",
                 note=note, answer_=events_answer(EVENTS_THEN), meaning_=EVENTS_MEANING,
                 main=[months, change_block("/stats/events", events_form("month", "2025-12", "2026-11", as_of=AS_OF_DAY),
                                            events_periods("12 months"))],
                 details=[cover], how=EVENTS_HOW,
                 use_=use("events", "2025-12..2026-11, period month", covered_slot(S.MONTH, COV_AT_CUT), cli, json,
                          cut_to=AS_OF_DAY, link=f"/stats/events?period=month&since=2025-12&until=2026-11&as_of={AS_OF_DAY}",
                          sql=API["stats-events-as-of"][1]),
                 related_=EVENTS_RELATED, state="the numbers as of an earlier insert day",
                 description=f"Events seen per month, as counted to insert day {AS_OF_DAY}.")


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
    "stats-events-month": {"form": "hbars", "src": ["bb.kind_day", "bb.coverage_month"], "asof": S.AS_OF, "src_line": False,
                           "data": _months_chart(S.EVENTS_MONTH, DEC_SO_FAR, "Events per created_at month",
                                                 "events per `created_at` month; hatched: low coverage; "
                                                 + OPEN, "Events", "events")},
    "stats-events-as-of": {"form": "hbars", "src": ["bb.kind_day", "bb.session"], "asof": S.AS_OF,
                           "asof_words": f'as of insert day <span class="nowrap">{AS_OF_DAY}</span>',
                           "data": _months_chart(EVENTS_THEN, None, "Events per created_at month, as of insert day 2026-12-01",
                                                 "events per `created_at` month, rows inserted up to 2026-12-01; hatched: "
                                                 "low coverage", "Events", "events")},
    "stats-events-day": {"form": "columns", "src": ["bb.kind_day"], "api": "stats-events-day", "asof": S.AS_OF, "src_line": False,
                         "data": dict(H.DAYS, what="Events per created_at day, last 30 days", above="events per day",
                                      below="`created_at` day (UTC), 2026", tip="events", col_day="Day",
                                      col_value="Events")},
    "stats-replication": {"form": "hbars", "src": ["bb.replication"], "asof": S.AS_OF, "src_line": False,
                          "data": {"rows": repl_rows(REPL), "what": "Notes by the number of relays seen holding them",
                                   "above": "relays seen holding the note at any time",
                                   "tip": "notes", "col_label": "Relays", "col_value": "Notes",
                                   "more": repl_shares(REPL)}},
    "stats-authors-month": {"form": "hbars", "src": ["bb.active_authors", "bb.coverage_month"], "asof": S.AS_OF, "src_line": False,
                            "data": _months_chart(AUTHORS, AUTHORS_DEC, "Keys that signed an event per created_at month",
                                                  "keys with an event in the month; hatched: low coverage; " + OPEN,
                                                  "Keys", "keys")},
    "stats-authors-week": {"form": "hbars", "src": ["bb.active_authors"], "asof": S.AS_OF, "src_line": False,
                           "data": {"rows": [(w, v, None, None) for w, _, v in WEEKS],
                                    "what": "Keys that signed an event per ISO week", "above": "keys with an event in the week",
                                    "tip": "keys", "col_label": "Week", "col_value": "Keys"}},
    "stats-authors-day": {"form": "columns", "src": ["bb.active_authors"], "asof": S.AS_OF, "src_line": False,
                          "data": {"days": H.DAYS["days"], "values": AUTHOR_DAYS,
                                   "what": "Keys that signed an event per created_at day, last 30 days",
                                   "above": "keys per day", "below": "`created_at` day (UTC), 2026", "tip": "keys",
                                   "col_day": "Day", "col_value": "Keys"}},
    "stats-deletions-month": {"form": "hbars", "src": ["bb.kind_day"], "asof": S.AS_OF, "src_line": False,
                              "data": {"rows": [(m, DEL5[m], None, None) for m in FULL],
                                       "what": "Deletion requests per created_at month",
                                       "above": "kind 5 events per `created_at` month", "tip": "requests",
                                       "col_label": "Month", "col_value": "Kind 5",
                                       "more": [("Kind 62", [DEL62[m] for m in FULL])]}},
    "stats-deletions-as-of": {"form": "hbars", "src": ["bb.kind_day"], "asof": S.AS_OF, "src_line": False,
                              "data": {"rows": [(m, DEL5_THEN[m], None, None) for m in FULL],
                                       "what": "Deletion requests per created_at month, as of insert day 2026-12-01",
                                       "above": "kind 5 events per `created_at` month, rows inserted up to 2026-12-01",
                                       "tip": "requests", "col_label": "Month", "col_value": "Kind 5",
                                       "more": [("Kind 62", [DEL62_THEN[m] for m in FULL])]}},
    "stats-overlap": {"form": "overlap", "src": ["bb.overlap"], "asof": S.AS_OF, "data": OVERLAP},
    "stats-delay": {"form": "doubling", "src": ["bb.delay_first"], "asof": S.AS_OF, "src_line": False,
                    "data": {"buckets": DELAY_BUCKETS, "classes": ["under 1 h", "late: `sync`", "late: `backdated`", "late: `unclassified`"],
                             "label": delay_label, "marks": [((0, 2), "half of the notes by here"), ((32, 64), "95 % by here")],
                             "what": "First live arrivals by delay after created_at",
                             "above": "first live arrivals of kind 1, by the time after `created_at`",
                             "below": "time after `created_at`, log scale: each column is twice as long as the one before; the column apart, "
                                      "at the left: before `created_at`; a part is at least 2 px high",
                             "tip": "events", "col_label": "Delay"}},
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
for _name in ("stats-events-as-of", "stats-behind-day", "stats-delay-provenance", "stats-replication-list"):
    CHARTS[_name]["src_line"] = False
# the small series of the index, 13 months to the last complete one; a month with low coverage is no point of the line
CHARTS.update({"stats-spark-events": {"form": "spark", "data": H.EVENTS13}, "stats-spark-keys": {"form": "spark", "data": H.KEYS13},
               "stats-spark-one": {"form": "spark", "data": ONE13}, "stats-spark-deletions": {"form": "spark", "data": DEL13},
               "stats-spark-gone": {"form": "spark", "data": H.GONE13}})

API = {
    "stats-events-as-of": ("/v1/stats/events?period=month&since=2025-12&until=2026-11&as_of=2026-12-01",
                           "SELECT toStartOfMonth(day) AS month, sum(n) AS events\nFROM bigbrotr.kind_day FINAL\n"
                           "WHERE ins <= toUInt16(toDate('2026-12-01')) AND day >= '2025-12-01' AND day < '2026-12-01'\n"
                           "GROUP BY month\nORDER BY month;\n-- the denominators at that cut, with the coverage of the "
                           "sessions: statistics, coverage"),
    "stats-events-month": ("/v1/stats/events?period=month&since=2025-12&until=2026-12",
                           "SELECT toStartOfMonth(day) AS month, sum(events) AS events\nFROM bb.kind_day\n"
                           "WHERE day >= '2025-12-01' AND day <= '2026-12-08'\nGROUP BY month\nORDER BY month;\n" + DENOM_NOTE),
    "stats-events-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                         "SELECT day, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                         "GROUP BY day\nORDER BY day;"),
    "stats-replication": ("/v1/stats/replication?month=2026-11&kinds=1",
                          "SELECT relays_min, relays_max, events\nFROM bb.replication\n"
                          "WHERE month = '2026-11-01' AND kind = 1\nORDER BY relays_min;"),
    "stats-authors-month": (AUTHORS_JSON,
                            "SELECT start, authors\nFROM bb.active_authors\nWHERE period = 'month' AND start >= '2025-12-01'\n"
                            "ORDER BY start;\n" + DENOM_NOTE),
    "stats-authors-week": ("/v1/stats/authors?period=week&since=2026-11-02&until=2026-12-06",
                           "SELECT start, authors\nFROM bb.active_authors\nWHERE period = 'week' AND start >= '2026-11-02'\n"
                           "ORDER BY start;"),
    "stats-authors-day": ("/v1/stats/authors?period=day&since=2026-11-09&until=2026-12-08",
                          "SELECT start, authors\nFROM bb.active_authors\nWHERE period = 'day' AND start >= '2026-11-09'\n"
                          "ORDER BY start;"),
    "stats-deletions-month": ("/v1/stats/deletions?since=2025-12&until=2026-11",
                              "SELECT toStartOfMonth(day) AS month, kind, sum(events) AS requests\nFROM bb.kind_day\n"
                              "WHERE kind IN (5, 62) AND day >= '2025-12-01' AND day < '2026-12-01'\nGROUP BY month, kind\nORDER BY month, kind;"),
    "stats-deletions-as-of": ("/v1/stats/deletions?since=2025-12&until=2026-11&as_of=2026-12-01",
                              "SELECT toStartOfMonth(day) AS month, kind, sum(n) AS requests\nFROM bigbrotr.kind_day FINAL\n"
                              "WHERE ins <= toUInt16(toDate('2026-12-01')) AND kind IN (5, 62)\n"
                              "  AND day >= '2025-12-01' AND day < '2026-12-01'\nGROUP BY month, kind\nORDER BY month, kind;"),
    "stats-overlap": ("/v1/stats/overlap?month=2026-11",
                      "SELECT relay_a, relay_b, a_in_b, b_in_a\nFROM bb.overlap\nWHERE month = '2026-11-01' AND relay_a != relay_b\n"
                      "ORDER BY relay_a, relay_b;"),
    "stats-delay": ("/v1/stats/delay?month=2026-11&kinds=1",
                    "SELECT from_s, to_s, late, sum(events) AS events\nFROM bb.delay_first\n"
                    "WHERE month = '2026-11-01' AND kind = 1\nGROUP BY from_s, to_s, late\nORDER BY from_s, late;\n"
                    "-- from_s NULL: before created_at; the page draws 0 to 1 s and 1 to 2 s as one column"),
    "stats-behind-day": ("/v1/stats/events?period=day&since=2026-11-09&until=2026-12-08",
                         "SELECT day, sum(events) AS events\nFROM bb.kind_day\nWHERE day >= '2026-11-09' AND day <= '2026-12-08'\n"
                         "GROUP BY day\nORDER BY day;"),
    "stats-delay-provenance": ("/v1/stats/delay?since=2026-01&until=2026-11&kinds=1",
                               "SELECT month, sum(events) AS events\nFROM bb.delay_first\n"
                               "WHERE month >= '2026-01-01' AND month <= '2026-11-01' AND kind = 1\nGROUP BY month\nORDER BY month;"),
    "stats-replication-list": ("/v1/stats/replication?month=2026-11&kinds=1",
                               "SELECT relays_min, relays_max, events\nFROM bb.replication\n"
                               "WHERE month = '2026-11-01' AND kind = 1\nORDER BY relays_min;"),
}
API["stats-replication-rebuilding"] = API["stats-replication"]


def pages():
    return [index_page(), events_page(), replication_page(), authors_page(), deletions_page(), deletions_as_of_page(),
            overlap_page(), overlap_pair_page(), delay_page(), as_of_page(), behind_page(), provenance_page(), list_page(),
            rebuilding_page(), monitor_page(), first_start_page()]
