"""Coverage (`/coverage`): how much of the past each collected relay was asked for, by method, with which result
(web.md#coverage). The month table on top holds the denominators that the statistics pages print.

Files: coverage.html, coverage-monitor-only.html (the installation runs only the census: nothing is collected).
"""
from datetime import datetime, timezone

import names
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
BANDS = {
    ("wss://relay.damus.io", "req"): ([("2021-01-01", "2022-03-01", "ok"), ("2022-03-01", "2022-04-15", "interrupted"),
                                       ("2022-04-15", "2026-12-09", "ok")], None),
    ("wss://relay.damus.io", "neg"): ([("2024-06-01", "2026-12-09", "ok")], None),
    ("wss://nos.lol", "req"): ([("2022-12-01", "2026-12-09", "ok")], None),
    ("wss://relay.primal.net", "req"): ([("2023-01-01", "2026-11-12", "ok"), ("2026-11-12", "2026-11-14", "saturated"),
                                         ("2026-11-14", "2026-12-09", "ok")], None),
    ("wss://relay.nostr.band", "req"): ([("2023-05-01", "2024-09-01", "interrupted"), ("2024-09-01", "2025-02-01", "ok"),
                                         ("2026-08-01", "2026-12-09", "ok")], ("2025-02-01", "2026-08-01", 88)),
    ("wss://nostr.wine", "req"): ([("2023-03-01", "2026-12-09", "ok")], None),
    ("wss://nostr.mom", "req"): ([("2023-08-01", "2026-11-30", "ok"), ("2026-11-30", "2026-12-09", "refused")], ("2026-11-30", "2026-12-09", 4)),
    ("wss://relay.nostr.bg", "req"): ([("2023-07-01", "2024-01-01", "interrupted"), ("2024-01-01", "2026-12-01", "ok")],
                                      ("2020-01-01", "2023-07-01", 212)),
    ("wss://nostr.oxtr.dev", "req"): ([("2024-04-01", "2025-08-01", "ok"), ("2025-08-01", "2026-03-01", "refused_age")],
                                      None),
}
QUEUE = 1388                                    # windows in the queue of the scheduler


def frac(t):
    return (ts(t) - T0).total_seconds() / (T1 - T0).total_seconds()


FORM = {"ok": "cell-full", "open": "band-open"}


def band(windows, label, uid):
    """One band on the created_at axis: a window in the form of its session result (full: ok; half: covered up to a
    point, interrupted, saturated, refused, budget; ring: refused_auth, refused_size, refused_age, violation,
    inconsistent); a time never asked is hatched; a thin line marks each new year."""
    out = [f'<defs><pattern id="pat-{uid}" width="6" height="6" patternUnits="userSpaceOnUse">'
           '<path d="M-1 7L7 -1M-1 1L1 -1M5 7L7 5" class="hl"/></pattern></defs>',
           f'<rect x="0" y="0" width="100%" height="12" class="hatchbox" fill="url(#pat-{uid})"/>']
    for t_from, t_to, status in windows:
        f0, f1 = frac(t_from), frac(t_to)
        st = f"x:{f0 * 100:.3f}%;width:max(2px, {max(0, f1 - f0) * 100:.3f}%)"
        tip = f"<title>{t_from} to {t_to} · {status}</title>"
        cls = names.state_of("session_status", status)
        out.append(f'<rect style="{st}" y="0" height="12" class="plate"/>')
        if cls == "ok":
            out.append(f'<rect style="{st}" y="2" height="8" class="cell-full">{tip}</rect>')
        elif cls == "part":
            out.append(f'<rect style="{st}" y=".5" height="11" class="cell-half">{tip}</rect>'
                       f'<rect style="{st}" y="6" height="6" class="cell-halffill">{tip}</rect>')
        else:
            out.append(f'<rect style="{st}" y=".75" height="10.5" class="cell-ring">{tip}</rect>')
    for year in range(T0.year + 1, T1.year + 1):
        f = frac(f"{year}-01-01")
        out.append(f'<line x1="{f * 100:.3f}%" x2="{f * 100:.3f}%" y1="-3" y2="15" class="yr"/>')
    return (f'<svg class="ch ch-band" width="100%" height="12" role="img" aria-label="{W.esc(label)}">'
            + "".join(out) + "</svg>")


def covered_share(windows, nxt=None):
    """covered_ratio: the share of the relay's window, from its oldest asked or queued created_at to now, that `ok`
    sessions cover."""
    start = min([ts(a_) for a_, _, _ in windows] + ([ts(nxt[0])] if nxt else []))
    return sum((ts(b) - ts(a_)).total_seconds() for a_, b, s in windows if s == "ok") / (T1 - start).total_seconds()


def history_of(url, method="req"):
    """(from month, covered_ratio) of a relay, from its bands: the list and the relay page read the same numbers."""
    windows, nxt = BANDS[(url, method)]
    frm = min(a_ for a_, _, s in windows if s == "ok")[:7]
    return frm, covered_share(windows, nxt)


def failed_words(windows):
    bad = [(a_, b, s) for a_, b, s in windows if s != "ok"]
    if not bad:
        return '<span class="muted">none</span>'
    return "; ".join(f'{W.lens("session_status", s)} {W.day(a_[:7])} to {W.day(b[:7])}' for a_, b, s in bad)


def next_words(nxt):
    if not nxt:
        return '<span class="muted">nothing queued</span>'
    a_, b, pos = nxt
    return f'{W.day(a_[:7])} to {W.day(b[:7])}{SEP}position {n(pos)} of {n(QUEUE)}'


def axis_head():
    return (f'History on <code>created_at</code>, {d("2020")} to now')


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
PARTS = [("2026-03", 210, 214, 19, 48), ("2026-04", 170, 112, 14, 46), ("2026-05", 165, 107, 13, 47),
         ("2026-06", 161, 104, 12, 48), ("2026-07", 158, 101, 12, 46), ("2026-08", 156, 99, 11, 45),
         ("2026-09", 154, 97, 10, 44), ("2026-10", 152, 96, 9, 44),
         (S.MONTH, S.COVERAGE_MONTH["partial"], S.COVERAGE_MONTH["refused"], S.COVERAGE_MONTH["paused"],
          S.COVERAGE_MONTH["not_asked"])]
CM = S.COVERAGE_MONTH
STATUSES = [v for vs in names.LISTS["session_status"][1].values() for v in vs]     # the order of names.html


def month_table():
    rows = []
    for m, part, ref, pau, nas in PARTS:
        _, col, cov, w = next(c for c in S.COVERAGE_MONTHS if c[0] == m)
        assert cov + part + ref + pau + nas == col, m
        lw = f'{W.pct(w, 0)}' + (f'{SEP}<b>low coverage</b>' if S.low_coverage(m) else "")
        rows.append([a(f"/coverage?by=month&month={m}", d(m)), n(col), n(cov), n(part), n(ref), n(pau), n(nas), lw,
                     W.big(S.EVENTS_MONTH[m])])
    cols = [C("Month", "key"), C("Collected", "num"), C("Covered", "num"), C("Partly", "num"), C("Refused", "num"),
            C("Paused", "num"), C("Not asked", "num"), C("Weighted", "num"), C("Events", "num")]
    return W.table(cols, rows, form="compare", dense=True) + W.cap(
                   f"Months by <code>created_at</code>. Collected: the relays read at any time from the start of "
                           "the month to the cut, so an older month has more. Each of them is counted once, in the first "
                           "column that holds for it, so the five parts add up to collected. "
                           "Weighted: the covered share weighted by events.")


def relay_cell(url):
    from routes.relays import relay_cell as rc
    return rc(url)


def relay_rows():
    rows = []
    for k, (windows, nxt) in BANDS.items():
        url, method = k
        uid = "cov-" + url.split("://")[1].replace(".", "-") + "-" + method
        rows.append([relay_cell(url), d(method), band(windows, f"{url} {method}: history on created_at", uid),
                     W.pct(covered_share(windows, nxt), 0), failed_words(windows), next_words(nxt)])
    return rows


COLS = [C("Relay", "key"), C("Method", "val", r=True), C(axis_head(), "val", k="", cls="bandc br"), C("Covered", "num", k="covered"),
        C("Interrupted and refused windows", "words", k="not covered"), C("Next window", "words", k="next window")]


def normal():
    q = "network=clearnet,tor&state=active"
    body = (W.title("Coverage", json="/v1/coverage?by=month",
                    sub=["how much of the past each collected relay gave, by method", f"complete to {W.day(S.COMPLETE_TO)}"])
            + W.block("months", "By month",
                      month_table()
                      + W.say(f"These months are the denominators of {a('/stats/replication', 'replication')}, "
                              f"seen only here, {a('/stats/events', 'events')} and {a('/stats/active-authors', 'active authors')}. A month with low coverage says so beside each number that rests on it."),
                      aside=f"complete to {W.day(S.COMPLETE_TO)}",
                      source=W.src(["bb.coverage_month"], json="/v1/coverage?by=month&since=2026-03&until=2026-11",
                                   sql="-- one row per relay, access and method; the five parts follow from these rows\n"
                                       "-- by the rule of the denominators (api.md#denominators)\n"
                                       "SELECT relay_url, access, method, covered_s / window_s AS covered, kinds_skipped, statuses\n"
                                       "FROM bb.coverage_month WHERE month = 202611\nORDER BY relay_url, access, method;"))
            + W.filters([("network", [("clearnet", "/coverage?network=clearnet", True, None), ("tor", "/coverage?network=tor", True, None),
                                      ("i2p", "/coverage?network=i2p", False, None), ("loki", "/coverage?network=loki", False, None)]),
                         ("state", [(s, f"/coverage?state={s}", s == "active", None) for s in ("active", "dormant", "blocked")]),
                         ("method", [("all", "/coverage", True, None)] + [(m, f"/coverage?method={m}", False, None) for m in ("req", "neg")]),
                         ("status", [("all", "/coverage", True, None)]
                          + [(s, f"/coverage?status={s}", False, None) for s in STATUSES if s != "open"])])
            + W.block("relays", "By relay and method",
                      key() + W.table(COLS, relay_rows(), form="list", size="wide", dense=True, extra_cls="relays")
                      + W.cap(f"Each band runs on <code>created_at</code> from {W.day('2020-01-01')} to now; a thin line marks each new year. "
                              "Covered: the share of the relay's span, from its oldest asked or queued window to now, with an <code>ok</code> session. A gap was never asked: "
                              "unknown, not zero. The queue position is the place of the next window in the scheduler.")
                      + W.pager(f"1–{len(BANDS)} of {n(1481)}{SEP}sorted by relay", f"/coverage?{q}&cursor=eyJrIjpbIndzczovL25vc3RyLm94dHIuZGV2Il19"),
                      aside=f"{n(1481)} relay and method pairs",
                      source=W.src(["bb.coverage(relay_url, method, access)"], json=f"/v1/coverage?{q}",
                                   sql="SELECT t_from, t_to, sessions\nFROM bb.coverage('wss://relay.nostr.bg', 'req', 'anon')\nORDER BY t_from;")))
    return W.Page("coverage.html", "/coverage", "Coverage", body, place="Coverage", json="/v1/coverage?by=month",
                  cli="bigbrotr coverage", state="a token holder")


def monitor_only():
    body = (W.title("Coverage", json="/v1/coverage?by=month", sub=["how much of the past each collected relay gave, by method"])
            + W.notice("note", "Not collected: this installation runs only the census",
                       "<code>collection.roles</code> is <code>[\"census\"]</code> in <code>/v1/meta</code>: no relay is asked "
                       "for events, so there is no session and no coverage to show. The relay pages show checks and health. "
                       "Every kind is <code>skip</code> in <code>[collect]</code>; a level for <code>default</code> or for a kind "
                       "starts collect.",
                       ways=['[collect] default = "full"', "bigbrotr config check"])
            + W.say(f"{a('/relays', 'Relays')} and their health are measured; events, sightings and statistics are not collected."))
    return W.Page("coverage-monitor-only.html", "/coverage", "Coverage", body, place="Coverage", json="/v1/coverage?by=month",
                  cli="bigbrotr coverage", state="monitor only: the census, no collection",
                  disabled={"Events": "not collected: this installation runs only the census",
                            "Statistics": "not collected: this installation runs only the census"})


def pages():
    return [normal(), monitor_only()]
