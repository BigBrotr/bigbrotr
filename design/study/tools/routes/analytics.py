"""The analytics pages of v0.8 (web.md#stats, statistics.md#v08): five questions about what relays give and keep,
each answered only on events that the relay was expected to hold or was asked for, each with its denominator; and
their three blocks on the relay page (web.md#relay).

Files: stats-arrival-spread.html, stats-id-checks.html, stats-deletion-compliance.html, stats-no-holder-left.html,
stats-selective-absence.html, stats-v08.html (the questions of v0.8 on /stats), relay-analytics.html (the relay page
with the blocks of v0.8). The states (web.md#states): stats-arrival-spread-not-recorded.html (provenance off for the
month), stats-no-holder-left-provenance.html (provenance off, then on), stats-deletion-compliance-meta.html (kinds 5
and 62 stored at meta), stats-selective-absence-list.html (a relay list of 3 relays), stats-analytics-monitor-only.html
(monitor only), stats-deletion-compliance-as-of.html (422: a month table has no as_of).

Every number is a field of its document: no total or share is computed here that the document does not carry.
"""
import math

import sample as S
import web as W
from routes import relay as R
from routes import stats as ST
from web import C, SEP, a, d, esc, n, q

VERSION = "0.8.0"
DOCS = "/docs/0.8"


def page(file, route, title, body, json=None, cli=None, state=None, **kw):
    return W.Page(file, route, title, body, place=kw.pop("place", "Statistics"), json=json, cli=cli, state=state,
                  version=VERSION, **kw)


def head(words, json, *facts):
    """The title line of a question of v0.8: the way back, "complete to", the short facts."""
    return W.title(words, json=json, sub=[a("/stats", "Statistics"), f"complete to {W.day(S.COMPLETE_TO)}", *facts])


def meaning(text):
    """The `meaning` field of the document, printed unchanged (api.md#res-stats): what the number counts."""
    return f'<p class="meaning"><span class="mk">What it counts</span> {text}</p>'


def cite(question, filt, denom, cmd, exact):
    """The cite string of the document (api.md#cut). A month table keeps only its latest state: its cite has no
    as_of to repeat, so the command has none."""
    tail = f" --as-of {S.COMPLETE_TO}" if exact else ""
    return W.cite(f"bigbrotr {VERSION} · {question} {filt} · {S.CITE_CUT} · {denom} · ./bigbrotr stats {cmd}{tail}")


def no_as_of(section):
    """A month table: the form offers no as_of; the page says why and links the section of its table."""
    return W.say(f"No <code>as_of</code>: this table keeps only its latest state, so an earlier insert day cannot be "
                 f'shown. How it is computed: <a href="{DOCS}/statistics#{section}">statistics, {esc(section)}</a>.')


def pct_or(served, not_served, rate, min_answers=20):
    """A rate of id checks: printed only with at least 20 classified answers; else the words, never a zero."""
    if served + not_served < min_answers or rate is None:
        return W.unknown("fewer than 20 answers")
    return W.pct(rate)


def host(url):
    return W.relay(url)


# ---------------------------------------------------------------- arrival spread
# The buckets of the table: b = 0 is a spread under 1 ms; b = i is 2^(i-1) <= spread < 2^i ms (statistics.md).
BANDS = [(2, "2", 2_104_330, 8.6, 2.0), (3, "3 to 4", 3_880_117, 9.4, 2.0), (5, "5 to 9", 3_402_881, 10.3, 2.1),
         (10, "10 to 19", 1_204_226, 11.6, 2.2), (20, "20 to 49", 402_117, 13.0, 2.3), (50, "50 or more", 18_904, 14.6, 2.4)]
B_MAX = 30                                              # 2^29 ms is 6.2 days: the horizon of 7 days ends in b = 30


def apportion(total, weights):
    s = sum(weights)
    raw = [total * w / s for w in weights]
    out = [int(x) for x in raw]
    for i in sorted(range(len(raw)), key=lambda i: raw[i] - out[i], reverse=True)[:total - sum(out)]:
        out[i] += 1
    return out


def raw_buckets(total, centre, sigma, kb):
    """Events per bucket b of one band: most spreads near the centre (log2 ms), and a tail of late copies."""
    w = [math.exp(-((b - centre) / sigma) ** 2 / 2) for b in range(B_MAX + 1)]
    tail = 0.035 * sum(w) / 14
    w = [x + (tail if 16 <= b <= (29 if kb < 50 else 26) else 0) for b, x in enumerate(w)]
    w[0] = 0 if kb >= 5 else w[0]
    return apportion(total, w)


def bounds(b):
    return (0, 1) if b == 0 else (2 ** (b - 1), 2 ** b)


def nearest(raw, p):
    """The bucket of the nearest-rank p-th value."""
    rank, acc = math.ceil(p * sum(raw)), 0
    for b, v in enumerate(raw):
        acc += v
        if acc >= rank:
            return b
    return len(raw) - 1


# the rows of a chart merge the small and the long buckets; each row is still a whole number of buckets
SHOWN = [(0, 6, "under 64 ms"), (7, 7, "64 to 128 ms"), (8, 8, "128 to 256 ms"), (9, 9, "256 to 512 ms"),
         (10, 10, "512 to 1,024 ms"), (11, 11, "1,024 to 2,048 ms"), (12, 12, "2,048 to 4,096 ms"),
         (13, 13, "4,096 to 8,192 ms"), (14, 14, "8,192 to 16,384 ms"), (15, 15, "16,384 to 32,768 ms"),
         (16, 16, "32,768 to 65,536 ms"), (17, 22, "65,536 to 4,194,304 ms"), (23, B_MAX, "4,194,304 ms or more")]
SPREAD = {kb: raw_buckets(total, c, s, kb) for kb, _, total, c, s in BANDS}
SPREAD_JSON = "/v1/stats/arrival-spread?month=2026-11&kinds=1"
SPREAD_SQL = ("SELECT kb, b, sum(n) AS events\nFROM bb.arrival_spread\nWHERE month = 202611 AND kind = 1\n"
              "GROUP BY kb, b\nORDER BY kb, b;")


def band_rows(kb):
    raw = SPREAD[kb]
    return [(lab, sum(raw[lo:hi + 1]), None, None) for lo, hi, lab in SHOWN]


def bound_cell(b):
    lo, hi = bounds(b)
    return f'<span class="nowrap">{n(lo)} to {n(hi)}</span> <span class="unit">ms</span>'


def spread_table(bands=BANDS):
    rows = []
    for kb, words, total, *_ in bands:
        raw = SPREAD[kb]
        top = max(b for b, v in enumerate(raw) if v)
        rows.append([d(kb), words, n(total), bound_cell(nearest(raw, .5)), bound_cell(nearest(raw, .95)), bound_cell(top)])
    return W.table([C("Band <code>k_band</code>", "key", k="band"), C("Relays with a live arrival", "words", k="relays"),
                    C("Events", "num"), C("p50", "val"), C("p95", "val"), C("Largest", "val", k="largest")],
                   rows, size="wide", dense=True)


def spread_page():
    form = ST.qform("/stats/arrival-spread", [
        W.field("month", "Created in", value="2026-11"),
        W.field("kinds", "Only these kinds", value="1"),
        W.field("since", "Created from", placeholder="2026-06"),
        W.field("until", "Created to", placeholder="2026-11"),
        ST.as_of_field()])
    charts = [W.block(f"k{kb}", f"Band {d(kb)}: {words} relays", W.chart(f"an-spread-{kb}"),
                      aside=f"{n(total)} events", span=6) for kb, words, total, *_ in BANDS]
    bands = W.block(
        "bands", "By band of k",
        spread_table()
        + W.cap("Each value is a bucket of the table, <code>[from, to)</code> in milliseconds. The spread grows with "
                "the number of relays, so two bands are never pooled: there is no line for all events."),
        source=W.src(["bb.arrival_spread"], json=SPREAD_JSON, sql=SPREAD_SQL))
    body = (head("Arrival spread across relays", SPREAD_JSON, f"kind {d(1)}, created {d(S.MONTH)}",
                 "live arrivals at this host only")
            + meaning("For one event, the time between its first and its last local live arrival on distinct relays "
                      "within 7 days of the first one.")
            + W.say("It is not propagation: relays do not pass events to each other. Clients send to several relays, "
                    "and other clients send again. It is measured from this host, on the relays it holds live sockets "
                    "to: a <code>req</code>, <code>neg</code> or import time is never an arrival.")
            + form + W.grid(bands, *charts)
            + cite("arrival-spread", "2026-11, kinds 1", "live arrivals at this host only", "arrival-spread --month 2026-11 --kinds 1",
                   True))
    return page("stats-arrival-spread.html", "/stats/arrival-spread", "Arrival spread across relays", body,
                json=SPREAD_JSON, cli="bigbrotr stats arrival-spread --month 2026-11 --kinds 1")


# ---------------------------------------------------------------- answers to id checks
# relay: announced (served, not_served, not_checkable, rate), claimed absent (served, not_served, not_checkable, rate)
IDC = [
    ("wss://relay.damus.io", (1_204, 3, 11), (2, 388, 9)),
    ("wss://nos.lol", (980, 0, 4), (1, 402, 12)),
    ("wss://relay.primal.net", (1_102, 41, 7), (0, 377, 3)),
    ("wss://relay.nostr.band", (211, 9, 88), (3, 96, 40)),
    ("wss://nostr.wine", (0, 0, 0), (0, 61, 2)),
    ("wss://relay.snort.social", (640, 2, 1), (0, 12, 0)),
    ("wss://offchain.pub", (0, 0, 0), (4, 180, 6)),
    ("wss://nostr.mom", (330, 18, 3), (7, 210, 5)),
]


def rate(served, not_served, num):
    k = served + not_served
    return None if k < 20 else num / k


IDC_ROWS = [(u, an, ca, rate(an[0], an[1], an[1]), rate(ca[0], ca[1], ca[0])) for u, an, ca in IDC]
IDC_JSON = "/v1/stats/id-checks?month=2026-11"
IDC_SQL = ("SELECT relay_url, claim, served, not_served, not_checkable\nFROM bb.id_checks\nWHERE month = 202611\n"
           "ORDER BY relay_url, claim;")


def sort_key(r):
    return -1 if r[3] is None else r[3]


def idc_table(rows):
    out = []
    for u, an, ca, ar, cr in rows:
        out.append([host(u), pct_or(an[0], an[1], ar), of(an[1], an[0] + an[1]), n(an[2]),
                    pct_or(ca[0], ca[1], cr), of(ca[0], ca[0] + ca[1]), n(ca[2])])
    sort = (f'Order: <b>announced and not served</b>, highest first{SEP}'
            f'{a("/stats/id-checks?month=2026-11&sort=served_rate", "claimed absent and served by id")}{SEP}'
            f'{a("/stats/id-checks?month=2026-11&sort=relay", "relay")}')
    return (W.say(sort)
            + W.table([C("Relay", "key"), C("Announced and not served", "val", k="announced, not served"),
                       C("Not served, of answers", "val", k="not served"), C("Not checkable", "num", k="not checkable"),
                       C("Claimed absent and served by id", "val", k="claimed absent, served", br=True),
                       C("Served, of answers", "val", k="served"), C("Not checkable", "num", k="not checkable")],
                      out, size="wide", dense=True))


def idc_page():
    form = ST.qform("/stats/id-checks", [
        W.field("month", "Asked in", value="2026-11"),
        W.field("relay", "Only this relay", placeholder="wss://relay.damus.io", wide=True),
        W.field("min_answers", "Answers for a rate", placeholder="20", hint="classified answers: served and not served"),
        ST.as_of_field()])
    rows = sorted(IDC_ROWS, key=sort_key, reverse=True)
    claims = W.block(
        "claims", "Two rates, never one",
        W.table([C("Rate", "key"), C("Of which answers", "words", k=""), C("What it says", "words", k="")], [
            ["announced and not served", "claim <code>announced</code>: the relay listed the id in its NIP-77 set",
             "the relay listed the id and did not give it when asked by id"],
            ["claimed absent and served by id", "claims <code>known</code> and <code>elsewhere</code>: a walk or the set "
             "said “not here”", "the relay gave the id when asked by id; only <code>served</code> carries information, "
             "most such ids are gone or were never sent to the relay"]], size="mid", dense=True)
        + W.cap(f"A rate needs at least {n(20)} classified answers (served and not served); with fewer it reads “fewer "
                "than 20 answers”, never a rate of 0. <code>not_checkable</code> is beside it: the relay closed, timed "
                "out or rate-limited the check."),
        span=12)
    table = W.block(
        "relays", f"By relay, asked in {d(S.MONTH)}", idc_table(rows),
        aside=f"spot checks of the history sessions{SEP}{n(len(rows))} of {n(S.COLLECTED)} relays shown",
        source=W.src(["bb.id_checks"], json=IDC_JSON, sql=IDC_SQL))
    body = (head("Answers to id checks", IDC_JSON, f"asked in {d(S.MONTH)}", f"<code>min_answers</code> {d(20)}")
            + meaning("What a relay did when a spot check asked it for an id by id.")
            + form + W.grid(claims, table)
            + cite("id-checks", "2026-11", "min_answers 20", "id-checks --month 2026-11", True))
    return page("stats-id-checks.html", "/stats/id-checks", "Answers to id checks", body, json=IDC_JSON,
                cli="bigbrotr stats id-checks --month 2026-11")


# ---------------------------------------------------------------- deletion compliance
# (relay, kind, told, still_served, still_announced, removed, unknown)
DC = [("wss://relay.damus.io", 7, 2_880, 0, 102, 2_611, 167), ("wss://relay.damus.io", 1, 1_402, 3, 41, 1_290, 68),
      ("wss://relay.primal.net", 1, 1_330, 18, 0, 1_204, 108), ("wss://nos.lol", 1, 1_211, 0, 12, 1_160, 39),
      ("wss://relay.nostr.band", 1, 980, 112, 230, 402, 236), ("wss://relay.snort.social", 1, 611, 0, 9, 588, 14),
      ("wss://nostr.wine", 1, 402, 0, 0, 380, 22), ("wss://nostr.mom", 1, 290, 4, 11, 251, 24),
      ("wss://relay.damus.io", 1059, 204, 0, 0, 0, 204)]
for _r in DC:
    assert _r[2] == sum(_r[3:]), _r
DC_JSON = "/v1/stats/deletion-compliance?month=2026-11"
DC_SQL = ("SELECT relay_url, kind, told, still_served, still_announced, removed,\n"
          "       told - still_served - still_announced - removed AS unknown\nFROM bb.deletion_compliance\n"
          "WHERE month = 202611\nORDER BY told DESC;")
DC_COLS = [C("Relay", "key"), C("Kind", "val", r=True), C("Told", "num"), C("Still served", "num", k="still served"),
           C("Still announced", "num", k="still announced"), C("Removed", "num"), C("Unknown", "num")]


def dc_rows(rows):
    out = []
    for u, k, told, ss, sa, rm, unk in rows:
        out.append([host(u), d(k), n(told), n(ss), n(sa), n(rm), n(unk)])
    return out


def dc_form():
    fields = [W.field("month", "Targets created in", value="2026-11"),
              W.field("relay", "Only this relay", placeholder="wss://relay.damus.io", wide=True),
              W.field("kinds", "Only these kinds", placeholder="1,7", hint="the kind of the target")]
    return ST.qform("/stats/deletion-compliance", fields)


def dc_page():
    classes = W.block(
        "classes", "The classes",
        W.table([C("Class", "key"), C("The latest evidence on the relay, 1 h after the request reached it", "words", k="")], [
            ["told", "the relay held the target before the request reached it, and has a sighting of the request: the denominator"],
            ["still served", "a spot check asked for the target by id and the relay gave it"],
            ["still announced", "an audit found the target still in the relay's NIP-77 set; on a NIP-77 relay without "
                                "an id check the answer is “still announced”, never “still served”"],
            ["removed", "the check was not served, or an audit found the copy gone, or a declared horizon covers it"],
            ["unknown", "no evidence; every target of a restricted kind (gift wraps, kind 1059) stays here"]],
            size="mid", dense=True)
        + W.cap("A relay that never received the request cannot comply with it: it is not in the table. Targets are "
                "those of the request's own author only."), span=12)
    table = W.block(
        "relays", f"By relay and kind, targets created in {d(S.MONTH)}",
        W.table(DC_COLS, dc_rows(DC), size="mid", dense=True)
        + no_as_of("deletion-compliance"),
        aside=f"kinds {d(5)} and {d(62)} requests{SEP}{n(len(DC))} rows",
        source=W.src(["bb.deletion_compliance"], json=DC_JSON, sql=DC_SQL))
    body = (head("Deletion compliance", DC_JSON, f"targets created in {d(S.MONTH)}", "no <code>as_of</code>: latest state")
            + meaning("For each valid deletion request and each relay that held a target before the request reached "
                      "it: what the relay did after it.")
            + dc_form() + W.grid(classes, table)
            + cite("deletion-compliance", "2026-11", "told per relay", "deletion-compliance --month 2026-11", False))
    return page("stats-deletion-compliance.html", "/stats/deletion-compliance", "Deletion compliance", body,
                json=DC_JSON, cli="bigbrotr stats deletion-compliance --month 2026-11")


def dc_as_of_page():
    """422: a month table has no as_of (api.md#cut). The problem links the section of its table, never a recipe."""
    note = W.notice("err", "Not kept per insert day",
                    "Deletion compliance keeps only its latest state, so it cannot show the numbers as they were on "
                    f"{W.day('2026-10-31')}. The latest state answers without <code>as_of</code>: "
                    f"{a('/stats/deletion-compliance', 'deletion compliance now')}.",
                    f'How the table is computed: <a href="{DOCS}/statistics#deletion-compliance">statistics, '
                    "deletion-compliance</a>. No SQL recipe gives it at an earlier cut.",
                    sr="Refused")
    body = (W.title("Deletion compliance", json="/v1/stats/deletion-compliance?month=2026-11&as_of=2026-10-31",
                    sub=[a("/stats", "Statistics"), f"HTTP {d(422)}", "type <code>invalid-filter</code>"])
            + dc_form() + note)
    return page("stats-deletion-compliance-as-of.html", "/stats/deletion-compliance?month=2026-11&as_of=2026-10-31",
                "Deletion compliance", body, json="/v1/stats/deletion-compliance?month=2026-11&as_of=2026-10-31",
                status=422, state="422 invalid-filter: a month table has no as_of")


def dc_meta_page():
    note = W.notice("note", "Not measured by this installation: kinds 5 and 62 are stored at level meta",
                    "Deletion compliance needs the tags of the requests, which name the targets. At level "
                    "<code>meta</code> a request is kept without its tags, so no target is known and no relay can be "
                    "judged. It is not a count of 0.",
                    "To measure it: set kinds 5 and 62 to <code>lean</code> or <code>full</code> in "
                    "<code>[store] levels</code>; requests stored from then on are counted.",
                    ways=["bigbrotr config check"])
    body = (head("Deletion compliance", DC_JSON, f"targets created in {d(S.MONTH)}")
            + meaning("For each valid deletion request and each relay that held a target before the request reached "
                      "it: what the relay did after it.")
            + dc_form() + note)
    return page("stats-deletion-compliance-meta.html", "/stats/deletion-compliance", "Deletion compliance", body,
                json=DC_JSON, cli="bigbrotr stats deletion-compliance --month 2026-11",
                state="kinds 5 and 62 stored at level meta")


# ---------------------------------------------------------------- no audited holder still has it
# month: events (with a holder), not_audited, caused, none_left; kind 1
NHL = {"2026-06": (11_402_117, 4_904_330, 288_117, 1_204), "2026-07": (12_880_204, 4_402_881, 301_446, 1_660),
       "2026-08": (13_604_118, 3_880_402, 330_204, 2_014), "2026-09": (14_102_330, 2_904_117, 352_880, 2_406),
       "2026-10": (14_880_442, 2_402_118, 381_904, 2_880), "2026-11": (15_102_330, 1_904_226, 402_117, 3_118)}
NHL_KINDS = [(1, "short text note", 15_102_330, 1_904_226, 402_117, 3_118),
             (7, "reaction", 23_880_117, 3_402_881, 611_204, 4_402),
             (6, "repost", 2_198_330, 290_117, 41_204, 612),
             (30023, "long-form article", 18_402, 2_104, 6_880, 4),
             (0, "metadata", 1_102_446, 140_330, 980_117, 0)]
NHL_JSON = "/v1/stats/no-holder-left?since=2026-06&until=2026-11&kinds=1"
NHL_SQL = ("SELECT month, kind, events, not_audited, caused, none_left\nFROM bb.no_holder_left\n"
           "WHERE month >= 202606 AND month <= 202611 AND kind = 1\nORDER BY month;")
OUTSIDE = "Relays outside this installation may still hold these events."


def nhl_form():
    return ST.qform("/stats/no-holder-left", [
        W.field("since", "Created from", value="2026-06"), W.field("until", "Created to", value="2026-11"),
        W.field("month", "Only one month", placeholder="2026-11"), W.field("kinds", "Only these kinds", value="1")])


def nhl_rows(months, prov=None):
    rows = []
    for m in months:
        if prov is not None and m not in prov:
            rows.append(W.hatch_row(f"{d(m)}: not recorded, provenance was off"))
            continue
        ev, na, ca, nl = NHL[m]
        rows.append([d(m), n(ev), n(nl), n(ca), n(na)])
    return rows


NHL_COLS = [C("Month", "key"), C("Events with a holder", "num", k="events"), C("No audited holder has it", "num", k="none left"),
            C("Gone for a stated cause", "num", k="caused"), C("Not audited", "num", k="not audited")]


def nhl_page():
    m11 = NHL[S.MONTH]
    figs = W.figs([(f"No audited holder has it, {d(S.MONTH)}", n(m11[3]), f"of {W.big(m11[0])} kind {d(1)} events with a holder"),
                   ("Not audited", n(m11[1]), "a holder had no audit after its first sighting there: unknown"),
                   ("Gone for a stated cause", n(m11[2]), "retention, superseded, deleted, expired: out of the set")],
                  "No holder left in short")
    chart = W.block(
        "months", f"Per month, kind {d(1)}",
        W.chart("an-nhl-month")
        + W.table(NHL_COLS, nhl_rows(list(NHL)), size="mid", dense=True)
        + W.cap(f"{OUTSIDE} A holder is a relay with a sighting of the event; an event counts only when every holder "
                "was audited after its first sighting there and its latest audit found the copy gone with no cause."),
        aside=f"by <code>created_at</code> month{SEP}{d('2026-06')} to {d(S.MONTH)}", span=12,
        source=W.src(["bb.no_holder_left"], json=NHL_JSON, sql=NHL_SQL))
    kinds = W.block(
        "kinds", f"By kind, {d(S.MONTH)}",
        W.table([C("Kind", "key"), C("Name", "words", k="name"), C("Events with a holder", "num", k="events"),
                 C("No audited holder has it", "num", k="none left"), C("Gone for a stated cause", "num", k="caused"),
                 C("Not audited", "num", k="not audited")],
                [[d(k), nm, n(ev), n(nl), n(ca), n(na)] for k, nm, ev, na, ca, nl in NHL_KINDS], size="wide", dense=True)
        + W.cap(f"Restricted kinds are out: no audit marks them gone. Kind {d(0)} is replaceable: an older version that "
                "a relay drops is superseded, a stated cause.")
        + no_as_of("no-holder-left"),
        span=12,
        source=W.src(["bb.no_holder_left"], json="/v1/stats/no-holder-left?month=2026-11",
                     sql="SELECT kind, events, none_left, caused, not_audited\nFROM bb.no_holder_left\n"
                         "WHERE month = 202611\nORDER BY events DESC;"))
    body = (head("No audited holder still has it", NHL_JSON, f"kind {d(1)}, created {d('2026-06')} to {d(S.MONTH)}",
                 "no <code>as_of</code>: latest state")
            + meaning("Events whose copy is gone from every relay seen holding them, each holder audited after its first "
                      "sighting there.")
            + W.lede(OUTSIDE)
            + nhl_form() + figs + W.grid(chart, kinds)
            + cite("no-holder-left", "2026-06..2026-11, kinds 1", "events with a holder", "no-holder-left --since 2026-06 "
                   "--until 2026-11 --kinds 1", False))
    return page("stats-no-holder-left.html", "/stats/no-holder-left", "No audited holder still has it", body,
                json=NHL_JSON, cli="bigbrotr stats no-holder-left --since 2026-06 --until 2026-11 --kinds 1")


PROV_ON = ["2026-09", "2026-10", "2026-11"]


def nhl_provenance_page():
    note = W.notice("note", "Provenance recorded for 3 of 6 months",
                    f"Provenance was <code>off</code> until {W.day('2026-08-31')} and is <code>all</code> from "
                    f"{W.day('2026-09-01')}. A holder is a relay with a sighting, so the months before have no holder "
                    "to audit: they are not recorded, hatched, never 0.")
    chart = W.block(
        "months", f"Per month, kind {d(1)}",
        W.chart("an-nhl-provenance")
        + W.table(NHL_COLS, nhl_rows(list(NHL), PROV_ON), size="mid", dense=True)
        + W.cap(OUTSIDE),
        aside=f"by <code>created_at</code> month{SEP}provenance recorded for 3 of 6 months", span=12,
        source=W.src(["bb.no_holder_left"], json=NHL_JSON, sql=NHL_SQL))
    body = (head("No audited holder still has it", NHL_JSON, f"kind {d(1)}, created {d('2026-06')} to {d(S.MONTH)}")
            + meaning("Events whose copy is gone from every relay seen holding them, each holder audited after its first "
                      "sighting there.")
            + note + nhl_form() + W.grid(chart)
            + cite("no-holder-left", "2026-06..2026-11, kinds 1", "provenance recorded for 3 of 6 months",
                   "no-holder-left --since 2026-06 --until 2026-11 --kinds 1", False))
    return page("stats-no-holder-left-provenance.html", "/stats/no-holder-left", "No audited holder still has it", body,
                json=NHL_JSON, cli="bigbrotr stats no-holder-left --since 2026-06 --until 2026-11 --kinds 1",
                state="provenance off, then on")


# ---------------------------------------------------------------- author-selective absence
EXPLANATIONS = [
    "The author's client may not have sent the events to this relay.",
    "The relay may admit writes per author: payment, allow lists, proof of work, NIP-70 protected events, size, rate "
    "or clock limits.",
    "A removal can have a cause that no event records.",
]
# (relay, kind, expected, refused_or_never, removed, audited, stated_limit)
SA = [("wss://relay.damus.io", 7, 1_102_881, 4_402, 11, 1_054_220, None),
      ("wss://relay.damus.io", 1, 412_330, 1_204, 38, 398_117, None),
      ("wss://relay.primal.net", 1, 401_226, 9_104, 210, 388_330, None),
      ("wss://nos.lol", 1, 380_117, 2_880, 0, 371_402, None),
      ("wss://relay.nostr.band", 1, 202_117, 18_402, 1_204, 120_881, None),
      ("wss://relay.snort.social", 1, 120_447, 611, 2, 118_204, None),
      ("wss://nostr.mom", 1, 58_330, 902, 0, 57_118, None)]
SA_LIMITED = [("wss://nostr.wine", 1, 61_204, 22_117, 0, 0, "payment_required")]
# (relay, author hex, kind, expected, days, refused_or_never, removed, audited)
SA_AUTH = [("wss://relay.primal.net", "c7e1f4a29b03d6e85f1a2b7c9d0e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7b8c9d0e", 1, 64, 11, 61, 0, 60),
           ("wss://relay.nostr.band", "3a9f0c1d2e4b5a6978c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f1a2", 1, 41, 9, 38, 1, 30),
           ("wss://relay.damus.io", S.PUBKEY, 1, 22, 6, 20, 1, 21)]
SA_JSON = "/v1/stats/selective-absence?month=2026-11"
SA_SQL = ("SELECT relay_url, kind, expected, refused_or_never, removed, audited\nFROM bb.selective_absence\n"
          "WHERE month = 202611\nORDER BY expected DESC;")
SA_AUTH_SQL = ("SELECT relay_url, author, kind, expected, days, refused_or_never, removed, audited\n"
               "FROM bb.selective_absence_author\nWHERE month = 202611 AND expected >= 20 AND days >= 5\n"
               "  AND (refused_or_never + removed) >= 0.9 * expected\nORDER BY relay_url;\n"
               "-- the relay share below 0.1: join bb.selective_absence on (month, relay_url, kind)")


def of(v, total):
    return f'{n(v)} <span class="unit">of</span> {n(total)}'


def removed_cell(rm, aud):
    return W.unknown("not audited") if aud == 0 else of(rm, aud)


def sa_rows(rows):
    return [[host(u), d(k), n(exp), of(ron, exp), removed_cell(rm, aud)] for u, k, exp, ron, rm, aud, _ in rows]


SA_COLS = [C("Relay", "key"), C("Kind", "val", r=True), C("Expected", "num"),
           C("Missing, never or refused", "val", k="never or refused"), C("Removed, of audited", "val", k="removed")]


def explanations_block():
    """The list of other explanations, under the heading and before the first number (api.md: `explanations`)."""
    items = "".join(f"<li>{esc(e)}</li>" for e in EXPLANATIONS)
    return (f'<section class="explain" aria-labelledby="h-explain"><h2 id="h-explain">Other explanations of a missing event</h2>'
            f'<ol class="explain-list">{items}</ol>'
            f'<p class="cap">This measurement cannot show why the events are missing. BigBrotr never sends another '
            "person's event to a relay to learn its own answer.</p></section>")


def expected_block():
    rules = [
        "The relay is a declared write relay of the author at <code>created_at</code>, and the author's events reach "
        f"the author's other declared write relays at a rate of at least {W.pct(0.8, 0)}; or the relay served the event "
        "to this installation before.",
        f"At least {n(3)} other relays served the event.",
        "The kind is not restricted, and the event has no removal cause but retention or unexplained.",
        f"A <code>req</code> or <code>neg</code> session that ended <code>ok</code> covers <code>created_at</code>, "
        f"asks the kind and ended at least {q(1, 'h')} after the event was first seen anywhere.",
        "The relay's NIP-11 document states no payment, restricted writes, proof of work above 0 or a size limit below "
        "the event; a relay that states one of the first three is shown apart, under its limit.",
    ]
    return W.block("expected", "Expected on a relay",
                   '<ol class="rules">' + "".join(f"<li>{r}</li>" for r in rules) + "</ol>"
                   + W.cap(f"Missing: never or refused (no sighting on the relay inside the session window), or removed "
                           "(the relay served it, then an audit found the copy gone with no cause). Removed counts only on "
                           "audited relays, and its denominator is the expected events inside an audit."),
                   span=12)


def authors_table(rows):
    out = []
    for u, pk, k, exp, days, ron, rm, aud in rows:
        who = a(f"/authors/{S.NPUB}", W.short(pk)) if pk == S.PUBKEY else W.short(pk)
        out.append([host(u), who, d(k), of(ron, exp), n(days), removed_cell(rm, aud)])
    return W.table([C("Relay", "key"), C("Author", "val"), C("Kind", "val", r=True),
                    C("Missing, never or refused", "val", k="never or refused"), C("Days", "num", k="distinct days"),
                    C("Removed, of audited", "val", k="removed")], out, size="wide", dense=True)


def sa_form():
    return ST.qform("/stats/selective-absence", [
        W.field("month", "Created in", value="2026-11"),
        W.field("relay", "Only this relay", placeholder="wss://relay.damus.io", wide=True),
        W.field("kinds", "Only these kinds", placeholder="1"),
        W.field("author_share", "Author share, at least", placeholder="0.9"),
        W.field("relay_share", "Relay share, below", placeholder="0.1")])


def sa_body(rows, limited, auth, extra="", coverage=None):
    per = W.block(
        "relays", f"By relay and kind, created in {d(S.MONTH)}",
        W.table(SA_COLS, sa_rows(rows), size="mid", dense=True)
        + W.cap(coverage or f"Sessions: {ST.covered_words(S.MONTH)}. A relay with no session that covered the month "
                "expects nothing here.")
        + no_as_of("selective-absence"),
        span=12, source=W.src(["bb.selective_absence"], json=SA_JSON, sql=SA_SQL))
    lim = W.block(
        "limits", "Relays that state a limit",
        W.table(SA_COLS[:3] + [C("Stated limit <code>stated_limit</code>", "val", k="stated limit")] + SA_COLS[3:],
                [[host(u), d(k), n(exp), d(sl), of(ron, exp), removed_cell(rm, aud)] for u, k, exp, ron, rm, aud, sl in limited],
                size="wide", dense=True)
        + W.cap("A relay whose NIP-11 document states a payment, restricted writes or proof of work admits writes per "
                "author by its own rule: its missing events are shown apart, under the limit it states, read now."),
        span=12, source=W.src(["bb.selective_absence"], json=SA_JSON + "&relay=wss://nostr.wine",
                              words="the stated limit: the relay's current NIP-11 document")) if limited else ""
    cells = W.block(
        "authors", "Author cells",
        authors_table(auth)
        + W.cap(f"Cells with at least {n(20)} expected events on at least {n(5)} distinct days, whose missing share is at "
                f"least {d('0.9')} while the relay's share for the kind is below {d('0.1')}. Twenty events on one day are "
                "one failure of one client, so the day count is part of the cell. Each cell has the other explanations "
                "above."),
        span=12, source=W.src(["bb.selective_absence_author"], json=SA_JSON, sql=SA_AUTH_SQL)) if auth else ""
    return extra + W.grid(expected_block(), per, lim, cells)


def sa_page():
    body = (head("Author-selective absence", SA_JSON, f"created {d(S.MONTH)}", "no <code>as_of</code>: latest state")
            + explanations_block()
            + meaning("Events that a relay was expected to hold and does not, counted per relay and kind and per relay, "
                      "author and kind.")
            + sa_form() + sa_body(SA, SA_LIMITED, SA_AUTH)
            + cite("selective-absence", "2026-11", "author_share 0.9 · relay_share 0.1", "selective-absence --month 2026-11",
                   False))
    return page("stats-selective-absence.html", "/stats/selective-absence", "Author-selective absence", body,
                json=SA_JSON, cli="bigbrotr stats selective-absence --month 2026-11")


LIST3 = ["wss://relay.example.org", "wss://nos.lol", "wss://relay.damus.io"]


def sa_list_page():
    note = W.notice("note", f"Nothing is expected: this installation collects a list of {n(3)} relays",
                    f"An event is expected on a relay only when at least {n(3)} other relays served it. Of the {n(3)} "
                    f"relays this installation collects, each has only {n(2)} others, so no event can be expected on "
                    "any of them. It is not a count of 0 missing events.",
                    f"To measure it: collect at least {n(4)} relays in <code>[collect] relays</code>, or the registry.")
    rows = "".join(f"<li>{host(u)}</li>" for u in LIST3)
    body = (head("Author-selective absence", SA_JSON, f"created {d(S.MONTH)}", f"of the {n(3)} relays this installation collects")
            + explanations_block()
            + meaning("Events that a relay was expected to hold and does not, counted per relay and kind and per relay, "
                      "author and kind.")
            + sa_form() + note
            + W.block("list", f"The {n(3)} relays this installation collects", f'<ul class="plain">{rows}</ul>'
                      + W.cap("A relay outside the list: not collected."),
                      source=W.src(["bb.selective_absence"], json=SA_JSON, words="the scope: the meta document")))
    return page("stats-selective-absence-list.html", "/stats/selective-absence", "Author-selective absence", body,
                json=SA_JSON, cli="bigbrotr stats selective-absence --month 2026-11",
                state="a relay list of 3 relays in place of the registry")


# ---------------------------------------------------------------- arrival spread, not recorded
def spread_not_recorded_page():
    note = W.notice("note", f"Not recorded: provenance was off in {S.MONTH}",
                    f"Provenance is <code>off</code> since {W.day('2026-10-14')}, so this installation keeps no sighting "
                    "and no arrival time: the spread of an event across relays was not recorded. It is not a spread of 0.",
                    f"Turning provenance on (<code>provenance = \"all\"</code> in <code>[collect]</code>) records arrivals "
                    "from then on; it cannot bring back the months before.",
                    ways=["bigbrotr config check"])
    body = (head("Arrival spread across relays", SPREAD_JSON, f"kind {d(1)}, created {d(S.MONTH)}",
                 "live arrivals at this host only")
            + meaning("For one event, the time between its first and its last local live arrival on distinct relays "
                      "within 7 days of the first one.")
            + ST.qform("/stats/arrival-spread", [W.field("month", "Created in", value="2026-11"),
                                                  W.field("kinds", "Only these kinds", value="1"), ST.as_of_field()])
            + note)
    return page("stats-arrival-spread-not-recorded.html", "/stats/arrival-spread", "Arrival spread across relays", body,
                json=SPREAD_JSON, cli="bigbrotr stats arrival-spread --month 2026-11 --kinds 1",
                state="provenance off for the month")


# ---------------------------------------------------------------- monitor only
def monitor_page():
    note = W.notice("note", "Not collected: this installation runs only the census",
                    "It checks relays and measures their health; it asks no relay for events, so no relay was seen "
                    "holding an event and none was audited. No number of this question exists here, not even 0.",
                    f"The relay pages ({a('/relays', 'relays')}) have the checks and the health.")
    body = (head("No audited holder still has it", NHL_JSON, f"kind {d(1)}, created {d('2026-06')} to {d(S.MONTH)}")
            .replace(f"complete to {W.day(S.COMPLETE_TO)}", "nothing to count")
            + meaning("Events whose copy is gone from every relay seen holding them, each holder audited after its first "
                      "sighting there.")
            + note)
    return page("stats-analytics-monitor-only.html", "/stats/no-holder-left", "No audited holder still has it", body,
                json=NHL_JSON, state="monitor only (the same words on the five pages of v0.8)")


# ---------------------------------------------------------------- the questions at v0.8
def v08_questions():
    d11 = next(r for r in DC if r[0] == S.RELAY and r[1] == 1)
    ans = [
        ("arrival-spread", "Arrival spread across relays", "time between the first and the last live arrival",
         f"{d(S.MONTH)}, kind {d(1)}, band {d(3)} to {d(4)} relays: p50 {bound_cell(nearest(SPREAD[3], .5))}"),
        ("id-checks", "Answers to id checks", "two rates per relay, never pooled",
         f"asked in {d(S.MONTH)}: {n(sum(1 for r in IDC_ROWS if r[3] is not None))} relays with an announced rate"),
        ("deletion-compliance", "Deletion compliance", "what relays did with the targets of a request",
         f"{d(S.MONTH)}, relay.damus.io, kind {d(1)}: {n(d11[5])} removed of {n(d11[2])} told"),
        ("no-holder-left", "No audited holder still has it", "events no audited holder still has",
         f"{d(S.MONTH)}, kind {d(1)}: {n(NHL[S.MONTH][3])}; not audited {n(NHL[S.MONTH][1])}"),
        ("selective-absence", "Author-selective absence", "expected events missing on a relay",
         f"{d(S.MONTH)}: {n(len(SA_AUTH))} author cells pass the thresholds"),
    ]
    rows = [[a(f"/stats/{slug}", name), what, answer, W.day(S.COMPLETE_TO)] for slug, name, what, answer in ans]
    return W.table([C("Question", "key", cls="w"), C("Asks", "words", k=""), C("The answer now", "words", k="answer", br=True),
                    C("Complete to", "time", k="complete to")], rows, size="wide")


def index_page():
    body = (W.title("Statistics", sub=["one page per question",
                                       "counts of what this installation saw, among the relays it covered"])
            + W.block("questions", "Questions", ST.questions(),
                      source=W.src(["bb.kind_day", "bb.replication", "bb.active_authors", "bb.deletion", "bb.overlap",
                                    "bb.delay_first"], words="each answer is a field of its question's document"))
            + W.block("analytics", "What relays give and keep",
                      v08_questions()
                      + W.say("Each is answered only on events that the relay was expected to hold or was asked for, "
                              "each with its denominator. They count what this installation saw; relays outside it may "
                              "differ."),
                      source=W.src(["bb.arrival_spread", "bb.id_checks", "bb.deletion_compliance", "bb.no_holder_left",
                                    "bb.selective_absence_author"], words="each answer is a field of its question's document")))
    return page("stats-v08.html", "/stats", "Statistics", body, state="the questions of v0.8 added")


# ---------------------------------------------------------------- the relay page at v0.8
RJSON = "/v1/stats/id-checks?relay=wss://relay.damus.io&since=2026-09&until=2026-11"
R_IDC = [("2026-09", (1_102, 2, 9), (1, 361, 7)), ("2026-10", (1_180, 6, 14), (3, 372, 11)),
         ("2026-11", IDC[0][1], IDC[0][2])]
R_DC = [("2026-09", 1, 1_204, 0, 30, 1_120, 54), ("2026-10", 1, 1_330, 2, 36, 1_230, 62),
        (S.MONTH, 1, 1_402, 3, 41, 1_290, 68), (S.MONTH, 7, 2_880, 0, 102, 2_611, 167), (S.MONTH, 1059, 204, 0, 0, 0, 204)]
R_SA = [(1, 412_330, 1_204, 38, 398_117), (7, 1_102_881, 4_402, 11, 1_054_220), (6, 88_402, 310, 0, 86_117),
        (0, 40_117, 88, 0, 39_880)]


def relay_idc_block():
    rows = []
    for m, an, ca in R_IDC:
        ar, cr = rate(an[0], an[1], an[1]), rate(ca[0], ca[1], ca[0])
        rows.append([d(m), pct_or(an[0], an[1], ar), of(an[1], an[0] + an[1]), n(an[2]),
                     pct_or(ca[0], ca[1], cr), of(ca[0], ca[0] + ca[1]), n(ca[2])])
    return W.block(
        "id-checks", "Answers to id checks",
        W.table([C("Month", "key"), C("Announced and not served", "val", k="announced, not served"),
                 C("Not served, of answers", "val", k="not served"), C("Not checkable", "num", k="not checkable"),
                 C("Claimed absent and served by id", "val", k="claimed absent, served", br=True),
                 C("Served, of answers", "val", k="served"), C("Not checkable", "num", k="not checkable")], rows,
                size="wide", dense=True)
        + W.cap(f"Two rates, never one; with fewer than {n(20)} classified answers a rate reads “fewer than 20 answers”. "
                + a("/stats/id-checks", "Every relay")),
        aside="spot checks of the history sessions", span=12,
        source=W.src(["bb.id_checks"], json=RJSON,
                     sql="SELECT month, claim, served, not_served, not_checkable\nFROM bb.id_checks\n"
                         "WHERE relay_url = 'wss://relay.damus.io' AND month >= 202609\nORDER BY month, claim;"))


def relay_dc_block():
    rows = [[d(m), d(k), n(t), n(ss), n(sa), n(rm), n(u)] for m, k, t, ss, sa, rm, u in R_DC]
    return W.block(
        "deletion-compliance", "Deletion compliance",
        W.table([C("Month", "key"), C("Kind", "val", r=True), C("Told", "num"), C("Still served", "num", k="still served"),
                 C("Still announced", "num", k="still announced"), C("Removed", "num"), C("Unknown", "num")], rows,
                size="mid", dense=True)
        + W.cap(f"Targets of requests that reached this relay, by the month of the target. Kind {d(1059)} is restricted: "
                f"its targets stay unknown. {a('/stats/deletion-compliance', 'Every relay')}"),
        aside="latest state", span=6,
        source=W.src(["bb.deletion_compliance"], json="/v1/stats/deletion-compliance?relay=wss://relay.damus.io&since=2026-09&until=2026-11",
                     sql="SELECT month, kind, told, still_served, still_announced, removed\nFROM bb.deletion_compliance\n"
                         "WHERE relay_url = 'wss://relay.damus.io' AND month >= 202609\nORDER BY month, kind;"))


def relay_sa_block():
    rows = [[f"kind {d(k)}", n(exp), of(ron, exp), of(rm, aud)] for k, exp, ron, rm, aud in R_SA]
    u, pk, k, exp, days, ron, rm, aud = SA_AUTH[2]
    cell = (f'<p class="cell-h">One author cell passes the thresholds: {a(f"/authors/{S.NPUB}", W.short(pk))}, kind {d(k)}: '
            f"{of(ron, exp)} expected events missing, never or refused, on {n(days)} distinct days; removed "
            f"{of(rm, aud)} audited.</p>"
            + '<ol class="explain-list">' + "".join(f"<li>{esc(e)}</li>" for e in EXPLANATIONS) + "</ol>")
    return W.block(
        "selective-absence", "Selective absence",
        W.table([C("Kind", "key"), C("Expected", "num"), C("Missing, never or refused", "val", k="never or refused"),
                 C("Removed, of audited", "val", k="removed")], rows, size="mid", dense=True)
        + cell
        + W.cap(f"Stated limits: none. The NIP-11 document of {W.at('2026-12-09 10:38:12Z')} states no payment, restricted "
                f"writes, proof of work or size limit. {a('/stats/selective-absence', 'Author-selective absence')}"),
        aside=f"created {d(S.MONTH)}", span=6,
        source=W.src(["bb.selective_absence", "bb.selective_absence_author"],
                     json="/v1/stats/selective-absence?relay=wss://relay.damus.io&month=2026-11",
                     sql="SELECT kind, expected, refused_or_never, removed, audited\nFROM bb.selective_absence\n"
                         "WHERE relay_url = 'wss://relay.damus.io' AND month = 202611\nORDER BY expected DESC;"))


def relay_page():
    body = (R.header(S.RELAY, R.damus_facts(), R.JSON, [R.LIMITED, "No alert about this relay."])
            + R.tabs("summary")
            + R.numbers()
            + W.grid(R.health_block(), R.latest_checks(), R.nip11_block(), R.seen_block(), R.soh_block(), R.removals_block(),
                     relay_idc_block(), relay_dc_block(), relay_sa_block(), R.history_block(), R.delay_block(),
                     R.sessions_block()))
    return page("relay-analytics.html", R.BASE, "Relay relay.damus.io", body, place="Relays", json=R.JSON,
                cli="bigbrotr relay show wss://relay.damus.io", state="the relay page of v0.8, with its three new blocks")


# ---------------------------------------------------------------- the charts of these pages
CHARTS = {f"an-spread-{kb}": {"form": "hbars", "src": ["bb.arrival_spread"], "asof": S.AS_OF,
                              "data": {"rows": band_rows(kb), "what": f"Events by arrival spread, band {kb}",
                                       "above": f"events whose live arrivals on {words} relays spread over this time; "
                                                f"kind 1, created {S.MONTH}",
                                       "below": "each bucket is twice as wide as the one before it; the first row and "
                                                "the last two rows hold several buckets. 65,536 ms is 1 min 6 s; "
                                                "4,194,304 ms is 1 h 9 min 54 s",
                                       "tip": "events", "col_label": "Spread", "col_value": "Events"}}
          for kb, words, *_ in BANDS}
CHARTS["an-nhl-month"] = {"form": "hbars", "src": ["bb.no_holder_left"], "asof": S.AS_OF,
                          "data": {"rows": [(m, NHL[m][3], None, None) for m in NHL],
                                   "what": "Events no audited holder still has, per month",
                                   "above": "kind 1 events per `created_at` month whose every holder, audited, no longer has them",
                                   "tip": "events", "col_label": "Month", "col_value": "No audited holder has it"}}
CHARTS["an-nhl-provenance"] = {"form": "hbars", "src": ["bb.no_holder_left"], "asof": S.AS_OF,
                               "data": {"rows": [(m, NHL[m][3] if m in PROV_ON else None, None if m in PROV_ON else "nr", None)
                                                 for m in NHL],
                                        "what": "Events no audited holder still has, per month",
                                        "above": "kind 1 events per `created_at` month; hatched: not recorded, provenance was off",
                                        "tip": "events", "col_label": "Month", "col_value": "No audited holder has it"}}


def pages():
    return [spread_page(), idc_page(), dc_page(), nhl_page(), sa_page(), index_page(), relay_page(),
            spread_not_recorded_page(), nhl_provenance_page(), dc_meta_page(), sa_list_page(), monitor_page(),
            dc_as_of_page()]
