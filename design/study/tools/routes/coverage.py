"""Coverage (`/coverage`): how much of the past each collected relay was asked for, by method, with which result
(web.md#coverage). The answer is the share of the last complete month; the months are the denominators of the statistics pages.

Files: coverage.html, coverage-monitor-only.html (the installation runs only the census: nothing is collected).
"""
from datetime import datetime, timedelta, timezone

import names
import sample as S
import web as W
from web import C, SEP, a, d, n

UTC = timezone.utc
T0 = datetime(2020, 1, 1, tzinfo=UTC)          # the axis of every band: created_at from 2020-01-01 to now
T1 = S.AS_OF


def ts(s):
    return datetime.fromisoformat(s).replace(tzinfo=UTC)


# the windows of each relay and method on the created_at axis (GET /v1/coverage?by=relay), merged when adjacent
# with the same status; a gap is a window never asked. next: (from, to, queue position) or None.
# A relay of class nip77 (NIP-77 tested) fetches its history with neg (collect.md); the others with req.
BANDS = {
    ("wss://relay.damus.io", "req"): ([("2021-01-01", "2022-03-01", "ok"), ("2022-03-01", "2022-03-28", "interrupted"),
                                       ("2022-03-28", "2026-12-09", "ok")], ("2022-03-01", "2022-03-28", 31)),
    ("wss://relay.damus.io", "neg"): ([("2024-06-01", "2026-12-09", "ok")], None),
    ("wss://nos.lol", "neg"): ([("2022-12-01", "2026-12-09", "ok")], None),
    ("wss://relay.primal.net", "neg"): ([("2023-01-01", "2026-11-12", "ok"), ("2026-11-12", "2026-11-14", "saturated"),
                                         ("2026-11-14", "2026-12-09", "ok")], None),
    ("wss://relay.nostr.band", "neg"): ([("2023-05-01", "2024-09-01", "interrupted"), ("2024-09-01", "2025-02-01", "ok"),
                                         ("2026-08-01", "2026-12-09", "ok")], ("2025-02-01", "2026-08-01", 88)),
    ("wss://nostr.wine", "req"): ([("2023-03-01", "2026-12-09", "ok")], None),
    ("wss://nostr.mom", "neg"): ([("2023-08-01", "2026-11-30", "ok"), ("2026-11-30", "2026-12-09", "refused")], ("2026-11-30", "2026-12-09", 4)),
    ("wss://relay.nostr.bg", "req"): ([("2023-07-01", "2024-01-01", "interrupted"), ("2024-01-01", "2026-12-01", "ok")],
                                      ("2020-01-01", "2023-07-01", 212)),
    ("ws://b4voatfeqlwlyipnmfwwqk2fh6dryjpsvoxbl2hcsdjztoct52c63qyd.onion", "neg"): ([("2024-06-01", "2026-12-09", "ok")], None),
    ("wss://offchain.pub", "req"): ([("2024-02-01", "2025-03-01", "ok"), ("2025-03-01", "2025-07-05", "interrupted"),
                                     ("2025-07-05", "2026-12-09", "ok")], None),
    ("wss://relay.snort.social", "neg"): ([("2022-01-01", "2026-12-09", "ok")], None),
    ("wss://nostr.oxtr.dev", "req"): ([("2024-04-01", "2025-08-01", "refused_age"), ("2025-08-01", "2026-12-09", "ok")],
                                      None),
}
QUEUE = 1388                                    # windows in the queue of the scheduler


def frac(t):
    return (ts(t) - T0).total_seconds() / (T1 - T0).total_seconds()


FORM = {"ok": "cell-full", "open": "band-open"}
BAND_MIN = 160          # the smallest band: the least width of its column (web.css, td.bandc)


def band(windows, label, uid):
    """One band on the created_at axis: a window in the form of its session result (full: ok; half: covered up to a
    point, interrupted, saturated, refused, budget; ring: refused_auth, refused_size, refused_age, violation; dotted:
    inconsistent); a time never asked is hatched; a thin line marks each new year."""
    out = [f'<defs><pattern id="pat-{uid}" width="6" height="6" patternUnits="userSpaceOnUse">'
           '<path d="M-1 7L7 -1M-1 1L1 -1M5 7L7 5" class="hl"/></pattern></defs>',
           f'<rect x="0" y="0" width="100%" height="12" class="hatchbox" fill="url(#pat-{uid})"/>']
    for t_from, t_to, status in windows:
        f0, f1 = frac(t_from), frac(t_to)
        # a window is 2 px wide at least: the rule is worked out for the smallest band (BAND_MIN px), as charts.geo
        st = f'x="{f0 * 100:.3f}%" width="{max(2 / BAND_MIN, f1 - f0) * 100:.3f}%"'
        tip = f"<title>{t_from} to {t_to} · {status}</title>"
        cls = names.state_of("session_status", status)
        out.append(f'<rect {st} y="0" height="12" class="plate"/>')
        if cls == "ok":
            out.append(f'<rect {st} y="2" height="8" class="cell-full">{tip}</rect>')
        elif cls == "part":
            out.append(f'<rect {st} y=".5" height="11" class="cell-half">{tip}</rect>'
                       f'<rect {st} y="6" height="6" class="cell-halffill">{tip}</rect>')
        else:
            out.append(f'<rect {st} y=".75" height="10.5" class="cell-ring">{tip}</rect>')
    for year in range(T0.year + 1, T1.year + 1):
        f = frac(f"{year}-01-01")
        out.append(f'<line x1="{f * 100:.3f}%" x2="{f * 100:.3f}%" y1="-3" y2="15" class="yr"/>')
    # in the list form the head of the column is hidden: the first row carries the years under its band
    return (f'<svg class="ch ch-band" width="100%" height="12" role="img" aria-label="{W.esc(label)}">'
            + "".join(out) + "</svg>" + f'<span class="yticks inrow" aria-hidden="true">{year_ticks()}</span>')


def covered_of_asked(windows):
    """covered_of_asked: the time of the `ok` windows over the time that sessions asked for."""
    length = lambda of: sum((ts(b) - ts(a_)).total_seconds() for a_, b, _ in of)
    return length([w for w in windows if w[2] == "ok"]) / length(windows)


def history_words(url):
    """How far back a relay is and whether that goes on (HistoryReach::words), from its bands."""
    windows, nxt = of_relay(url)
    frm = d(min(a_ for a_, _, s in windows if s == "ok")[:7])
    if nxt:
        return f"back to {frm}, still asking"
    return f"all of it, from {frm}"


def failed_words(windows):
    bad = [(a_, b, s) for a_, b, s in windows if s != "ok"]
    if not bad:
        return '<span class="muted">none</span>'
    return "; ".join(f'<span class="nowrap">{W.lens("session_status", s)} {span_words(a_, b)}</span>' for a_, b, s in bad)


def span_words(a_, b):
    """The months of a window: one month once, a longer window from and to (b is the first day after it)."""
    last = (datetime.fromisoformat(b) - timedelta(days=1)).strftime("%Y-%m")
    return W.day(a_[:7]) if a_[:7] == last else f"{W.day(a_[:7])} to {W.day(last)}"


def next_words(nxt):
    if not nxt:
        return '<span class="muted">nothing queued</span>'
    a_, b, pos = nxt
    return f'<span class="nowrap">{span_words(a_, b)}</span>{SEP}<span class="nowrap">position {n(pos)} of {n(QUEUE)}</span>'


def year_ticks():
    """The years of the axis as SVG text, each at the place of its year line: a place is an attribute, never a style."""
    marks = "".join(f'<text x="{frac(f"{y}-01-01T00:00:00Z") * 100:.2f}%" y="12" class="tick"'
                    + ('' if y == 2020 else ' text-anchor="middle"') + f">{y}</text>" for y in (2020, 2022, 2024, 2026))
    return f'<svg class="ch ch-yticks" width="100%" height="16" aria-hidden="true">{marks}</svg>'


def axis_head():
    """The head of the band column: its words, then the years under them at the place of each year line."""
    ticks = year_ticks()
    return (f'History, by the date of the events, {d("2020")} to now<span class="yticks" aria-hidden="true">{ticks}</span>')


def key():
    """The forms of a band, drawn with the band's own sizes."""
    def sw(inner, defs=""):
        return f'<svg class="ch ch-key" width="24" height="12" aria-hidden="true">{defs}{inner}</svg>'
    pat = ('<defs><pattern id="pat-key-cov" width="6" height="6" patternUnits="userSpaceOnUse">'
           '<path d="M-1 7L7 -1M-1 1L1 -1M5 7L7 5" class="hl"/></pattern></defs>')
    return ('<p class="chart-key cov-key">'
            f'<span class="kp">{sw("<rect y=\"2\" width=\"24\" height=\"8\" class=\"cell-full\"/>")}<code>ok</code>: covered</span>'
            f'<span class="kp">{sw("<rect x=\".5\" y=\".5\" width=\"23\" height=\"11\" class=\"cell-half\"/><rect y=\"6\" width=\"24\" height=\"6\" class=\"cell-halffill\"/>")}'
            'covered up to a point</span>'
            f'<span class="kp">{sw("<rect x=\".75\" y=\".75\" width=\"22.5\" height=\"10.5\" class=\"cell-ring\"/>")}'
            'covers nothing</span>'
            f'<span class="kp">{sw("<rect width=\"24\" height=\"12\" class=\"hatchbox\" fill=\"url(#pat-key-cov)\"/>", pat)}'
            'never asked: unknown, not empty</span></p>')


# by=month for 2026-03..2026-11: (month, partly, refused, paused, not asked). Collected, covered, weighted ratio and
# low coverage come from S.COVERAGE_MONTHS, events from S.EVENTS_MONTH, so every page shows the same months.
PARTS = [("2026-03", 150, 160, 15, 44), ("2026-04", 110, 56, 12, 42), ("2026-05", 104, 52, 12, 42),
         ("2026-06", 100, 50, 11, 42), ("2026-07", 97, 46, 11, 41), ("2026-08", 95, 43, 10, 41),
         ("2026-09", 93, 42, 6, 42), ("2026-10", 96, 41, 11, 44),
         (S.MONTH, S.COVERAGE_MONTH["partial"], S.COVERAGE_MONTH["refused"], S.COVERAGE_MONTH["paused"],
          S.COVERAGE_MONTH["not_asked"])]
CM = S.COVERAGE_MONTH
STATUSES = [v for vs in names.LISTS["session_status"][1].values() for v in vs]     # the order of names.html


def month_table():
    rows = []
    for m, part, ref, pau, nas in PARTS:
        _, col, cov, w = next(c for c in S.COVERAGE_MONTHS if c[0] == m)
        assert cov + part + ref + pau + nas == col, m
        lw = W.pct(w, 1)
        low = ' <span class="words muted">low coverage</span>' if S.low_coverage(m) else ""
        rows.append([a(f"/coverage?by=month&month={m}", d(m)) + low, n(col), n(cov), n(part),
                     n(ref), n(pau), n(nas), lw, W.big(S.EVENTS_MONTH[m])])
    cols = [C("Month", "key"), C("Collected", "num"), C("Covered", "num"),
            C("Partly", "num"), C("Refused", "num"), C("Paused", "num"), C("Not asked", "num"), C("Weighted", "num"),
            C("Events seen", "num")]
    return W.table(cols, rows, form="compare", dense=True)


CHARTS = {
    "coverage-months": {"form": "stacked", "src": ["bb.coverage_month"], "api": "coverage-months", "asof": S.AS_OF,
                        "data": {"months": [m for m, *_ in PARTS], "what": "The collected relays by month",
                                 "above": "relays collected", "below": "month of the events (UTC)", "table": month_table(),
                                 "looks": ["cell-full", "cell-halffill", "cell-ring", "bar", "hatchbox"],
                                 "parts": [("covered", [cov for m in PARTS for name, _, cov, _ in S.COVERAGE_MONTHS if name == m[0]])]
                                 + [(word, [m[i] for m in PARTS]) for i, word in enumerate(("partly", "refused", "paused", "not asked"), 1)]}},
}
API = {
    "coverage-months": ("/v1/coverage?by=month&since=2026-03&until=2026-11",
                        "-- one row per relay, access and method; the five parts follow from these rows\n"
                        "-- by the rule of the denominators (statistics, coverage)\n"
                        "SELECT relay_url, access, method, covered_s / window_s AS covered, kinds_skipped, statuses\n"
                        "FROM bb.coverage_month WHERE month = '2026-11-01'\nORDER BY relay_url, access, method;"),
}


def month_how():
    return W.how([("Collected", "The relays read at any time from the start of the month to the cut, so an older month has more."),
                  ("Covered, partly, refused, paused, not asked", "Each collected relay is counted once, in the first column that "
                   "holds for it: an <code>ok</code> session covers the month; a session covers a part of it; the relay refused; "
                   "its host is paused; no session asked yet."),
                  ("Weighted", "The covered share with each relay weighted by its events of the three months before."),
                  ("Low coverage", "A month whose covered share or weighted share is under 0.8. A number that rests on it says "
                                   "so, and no change is printed against it.")],
                 more=f"These months are the denominators of {a('/stats/events', 'the events')}, {a('/stats/authors', 'the keys that signed an event')}, "
                      f"{a('/stats/replication', 'replication')} and “on no other relay”.")


def relay_cell(url):
    from routes.relays import relay_cell as rc
    return rc(url)


def of_relay(url):
    """The windows of a relay whatever the method, and its next one: a time that one method covered is covered."""
    methods = [BANDS[k] for k in sorted(BANDS) if k[0] == url]
    windows = [w for of, _ in methods for w in of]
    edges = sorted({t for a_, b, _ in windows for t in (a_, b)})
    out = []
    for a_, b in zip(edges, edges[1:]):
        got = [s for x, y, s in windows if x <= a_ and b <= y]
        if got:
            s = "ok" if "ok" in got else got[0]
            if out and out[-1][1:] == (a_, s):
                a_ = out.pop()[0]
            out.append((a_, b, s))
    ok = [w for w in out if w[2] == "ok"]
    waits = [nxt for _, nxt in methods if nxt and not any(a_ <= nxt[0] and nxt[1] <= b for a_, b, _ in ok)]
    return out, waits[0] if waits else None


RELAYS = sorted({url for url, _ in BANDS})


def far_back(url, windows):
    """The words of a relay, with the share of the asked time that is covered when a part of it is missing."""
    share = covered_of_asked(windows)
    return history_words(url) + (f' <span class="under">{W.pct(share)} of the asked time</span>' if share < 1 else "")


def relay_rows():
    rows = []
    for url in RELAYS:
        windows, nxt = of_relay(url)
        uid = "cov-" + url.split("://")[1].replace(".", "-")
        rows.append([relay_cell(url), band(windows, f"{url}: history on created_at", uid),
                     far_back(url, windows), failed_words(windows), next_words(nxt)])
    return rows


COLS = [C("Relay", "key"), C(axis_head(), "val", k="", cls="bandc br"), C("How far back", "words", k="how far back"),
        C("Stopped windows", "words", k="stopped windows"), C("Next window", "words", k="next window")]


BEFORE = next(c for c in S.COVERAGE_MONTHS if c[0] == "2026-10")
LOW = ", ".join(W.month(m[0]) for m in PARTS if S.low_coverage(m[0]))


def normal():
    q = "network=clearnet,tor&state=active"
    body = (W.title("Coverage",
                    sub=["what part of the past each collected relay was asked for, and with which result"])
            + W.headline(W.pct(CM["relays_covered"] / CM["relays_collected"]), f"of the relays collected covered {W.month(S.MONTH)}",
                         f"{W.pct(BEFORE[2] / BEFORE[1])} in {W.month(BEFORE[0])}",
                         also=[(n(CM["relays_covered"]), f"of {n(CM['relays_collected'])} relays"),
                               (n(CM["not_asked"]), "not asked yet: nobody knows here what they have")])
            + W.block("months", "By month",
                      W.chart("coverage-months")
                      + (W.cap(f"<b>Low coverage</b>: {LOW}") if LOW else "")
                      + W.more(a("/coverage?by=month&since=2025-12&until=2026-02", "The earlier months"))
                      + month_how())
            + W.block("relays", "By relay",
                      W.filters([("network", [("clearnet", "/coverage?network=clearnet", True, None), ("tor", "/coverage?network=tor", True, None),
                                      ("i2p", "/coverage?network=i2p", False, None), ("loki", "/coverage?network=loki", False, None)]),
                         ("state", [(s, f"/coverage?state={s}", s == "active", None) for s in ("active", "dormant", "blocked")]),
                         ("method", [("all", "/coverage", True, None)] + [(m, f"/coverage?method={m}", False, None) for m in ("req", "neg")]),
                         ("status", [("all", "/coverage", True, None)]
                          + [(s, f"/coverage?status={s}", False, None) for s in STATUSES if s != "open"])])
                      + key() + W.table(COLS, relay_rows(), form="list", size="wide", dense=True, extra_cls="relays")
                      + W.how([("A band", f"The dates of the events from {W.day('2020-01-01')} to now; a thin line marks each new year. A gap was never "
                                          "asked: unknown, not zero."),
                               ("How far back", "The oldest month that a session read, and whether history goes on. The share stands there when "
                                                "a part of the asked time was not read. All of it is all that the relay gave: a relay "
                                                "can drop old events and not say so."),
                               ("Next window", "Its place in the queue of the history.")])
                      + W.pager(f"1–{len(RELAYS)} of {n(S.COLLECTED)}{SEP}sorted by relay", f"/coverage?{q}&cursor=" + W.cursor([RELAYS[-1]], "0b5f")),
                      aside=f"{n(S.COLLECTED)} relays",
                      source=W.src(["bb.coverage(relay_url, method, access)"], json=f"/v1/coverage?{q}",
                                   sql="SELECT t_from, t_to, sessions\nFROM bb.coverage('wss://relay.nostr.bg', 'req', 'anon')\nORDER BY t_from;")))
    return W.Page("coverage.html", "/coverage", "Coverage", body, place="Coverage", json="/v1/coverage?by=month",
                  operator=False, public=True,
                  description=f"{S.COVERAGE_MONTH['relays_covered']:,} of {S.COVERAGE_MONTH['relays_collected']:,} collected relays covered {S.MONTH}. Data to {S.COMPLETE_TO}.",
                  cli="bigbrotr coverage --by month", state="an anonymous reader: the share of the last month, the months as columns of five parts, then each relay")


def monitor_only():
    body = (W.title("Coverage", sub=["what part of the past each collected relay was asked for, and with which result"])
            + W.notice("note", "Not collected: this installation runs only the census",
                       "<code>collection.roles</code> is <code>[\"census\"]</code> in <code>/v1/meta</code>: no relay is asked "
                       "for events, so there is no session and no coverage to show. The relay pages show checks and health. "
                       "Every kind is <code>skip</code> in <code>[collect]</code>; a level for <code>default</code> or for a kind "
                       "starts collect.",
                       ways=W.MONITOR_WAYS)
            + W.say(f"{a('/relays', 'Relays')} and their health are measured; events, sightings and statistics are not collected."))
    return W.Page("coverage-monitor-only.html", "/coverage", "Coverage", body, place="Coverage", json="/v1/coverage?by=month",
                  cli="bigbrotr coverage --by month", state="monitor only: the census, no collection",
                  disabled=W.MONITOR_OFF)


def pages():
    return [normal(), monitor_only()]
