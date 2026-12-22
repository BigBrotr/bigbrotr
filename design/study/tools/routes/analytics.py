"""The analytics pages of v0.8 (web.md#stats, statistics.md#v08): five questions about what relays give and keep,
each answered only on events that the relay was expected to hold or was asked for, each with its denominator; and
their three blocks on the relay page (web.md#relay).

Files: stats-arrival-spread.html, stats-spot-checks.html, stats-deletion-compliance.html, stats-no-holder-left.html,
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
from web import C, NB, SEP, a, d, esc, n, q

RELEASE = "0.8.0"
DOCS = W.doc("")[:-1]
LATEST = "the last state"                               # the fact of a month table (api.md#cut), on each of its pages
# the time of the NIP-11 document of relay.damus.io: the one the relay page's NIP-11 block shows
NIP11_AT = R.NIP11_AT
RESTART = "docker compose restart collect"              # a change of [collect] applies when collect restarts (config.md#reload)


def page(file, route, title, body, json=None, cli=None, state=None, **kw):
    return W.Page(file, route, title, body, place=kw.pop("place", "Statistics"), json=json, cli=cli, state=state, **kw)


def http(status, typ, *more):
    """The answer of a page that is not 200, under its notice, as on the pages of v0.6."""
    return W.cap(f"HTTP {d(status)} <code>{typ}</code>" + "".join(f"{SEP}{m}" for m in more))


def use(question, filt, denom, cmd, json, exact, sql=None, sql_doc=None):
    """"Use these numbers" of a question of v0.8. The denominator slot of its cite is the params of the answer as
    name value pairs, or "params none" (api.md#cut). A month table keeps only its last state: its cite has no as_of."""
    return ST.use(question, filt, denom, cmd, json, as_of=exact, sql=sql, sql_doc=sql_doc,
                  link=(json.replace("/v1", "", 1) + f"&as_of={S.COMPLETE_TO}") if exact else None)


LAST_STATE = "This table keeps only its last state: an earlier insert day cannot be shown."


def computed(section, words="How it is computed"):
    """The link to the section of the statistics documentation that computes a table: the words are the link, so a
    line never breaks inside the name of the section."""
    return f'<a href="{DOCS}/statistics#{section}">{words}</a>'


def how_more(section):
    return f'{computed(section, "How the table is computed")}. {ST.HOW_MORE}'


def month_links(route, extra=""):
    return ST.periods(route, [(S.MONTH, "month=2026-11" + extra, True), ("2026-10", "month=2026-10" + extra, False),
                              ("2026-09", "month=2026-09" + extra, False)], "month")


def withheld(kind):
    """An anonymous reader in public mode sees no count of a withheld kind per relay (web.md#withheld)."""
    return kind in S.WITHHELD_KINDS


def pct_or(served, not_served, rate, min_answers=20):
    """A rate of spot checks: printed only with at least 20 classified answers; else the words, never a zero."""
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


HORIZON_MS = 7 * 86_400_000                            # the last bucket ends at the horizon of 7 days


def shown_label(lo, hi):
    """The words of a chart row: milliseconds up to 131,072 ms, then the unit a reader counts in."""
    a_, b_ = bounds(lo)[0], min(bounds(hi)[1], HORIZON_MS)
    if lo == 0:
        return f"under {b_:,} ms"
    return f"{a_:,} to {b_:,} ms" if b_ <= 131_072 else span_words(a_, b_).replace(NB, " ")


# Every row of a chart is two buckets, a factor of 4 in time, so no row is wider than another and a bar is never a
# peak by its width. The last row takes bucket 30 too: it ends at the horizon of 7 days (a factor of 4.5).
SHOWN = [(b, b + 1) for b in range(0, 28, 2)] + [(28, B_MAX)]
SPREAD = {kb: raw_buckets(total, c, s, kb) for kb, _, total, c, s in BANDS}
SPREAD_JSON = "/v1/stats/arrival-spread?month=2026-11&kinds=1"
SPREAD_SQL = ("SELECT k_band, from_ms, to_ms, sum(events) AS events\nFROM bb.arrival_spread\n"
              "WHERE month = '2026-11-01' AND kind = 1\nGROUP BY k_band, from_ms, to_ms\nORDER BY k_band, from_ms;")


def band_rows(kb):
    raw = SPREAD[kb]
    return [(shown_label(lo, hi), sum(raw[lo:hi + 1]), None, None) for lo, hi in SHOWN]


def span_words(lo, hi):
    """A long span in the unit a reader counts in, the unit of its end: 268,435,456 to 536,870,912 ms is 3.1 to 6.2 d."""
    unit, size = next((u, s) for u, s in (("d", 86_400_000), ("h", 3_600_000), ("min", 60_000), ("s", 1_000), ("ms", 1))
                      if hi >= 2 * s)

    def one(v):
        return f"{v / size:.1f}".rstrip("0").rstrip(".")
    return f"{one(lo)} to {one(hi)}{NB}{unit}"


def bound_cell(b, long=False):
    """A bucket [from, to) in ms; the unit never parts from its number. long: the same span in days or hours after it."""
    lo, hi = bounds(b)
    out = f'<span class="nowrap">{n(lo)} to {n(hi)}{NB}<span class="unit">ms</span></span>'
    if long and hi >= 120_000:
        out += f' <span class="unit nowrap">({span_words(lo, hi)})</span>'
    return out


def spread_fields():
    """The fields of /stats/arrival-spread: one list, for the page and for each of its states."""
    return [W.field("month", "Created in", value="2026-11"),
            W.field("kinds", "Only these", value="1"),
            W.field("since", "Created from", placeholder="2026-06"),
            W.field("until", "Created to", placeholder="2026-11"),
            ST.as_of_field()]


def spread_table(bands=BANDS):
    rows = []
    for kb, words, total, *_ in bands:
        raw = SPREAD[kb]
        top = max(b for b, v in enumerate(raw) if v)
        rows.append([d(kb), words, n(total), bound_cell(nearest(raw, .5)), bound_cell(nearest(raw, .95)),
                     bound_cell(top, long=True)])
    return W.table([C("Band <code>k_band</code>", "key"), C("Relays with a live arrival", "words"),
                    C("Events", "num"), C("p50", "val", br=True), C("p95", "val"), C("Largest", "val")],
                   rows, size="wide", dense=True)


SPREAD_Q = "How long from the first relay to the last?"
SPREAD_CLI = "arrival-spread --month 2026-11 --kinds 1"
SPREAD_MEANING = ("For one event, the time between its first and its last local live arrival on distinct relays within 7 "
                  "days of the first one.")
SPREAD_HOW = [
    "Only live arrivals count, at this host, on the relays it holds live sockets to: a <code>req</code>, "
    "<code>neg</code> or import time is never an arrival. Relays do not pass events to each other: clients send to "
    "several relays, and other clients send again.",
    "An event is in the band of the number of relays with a live arrival of it. The spread grows with the number of "
    "relays, so two bands are never pooled: there is no line for all events.",
    "Each value is a bucket of the table, <code>[from, to)</code> in milliseconds; the buckets double. The last "
    f"bucket ends at the horizon of {q(7, 'd')}.",
    f"Each row of a chart is two buckets, a factor of {d(4)} in time, so every row but the first and the last has the "
    "same width on a log scale. Each band is drawn on its own scale: compare the shapes, not the bar lengths.",
    "Another host sees other spreads.",
]
SPREAD_RELATED = [("How fast does an event arrive?", "/stats/delay"), ("Which relays deliver first?", "/stats/first-arrival"),
                  ("On how many relays was each event seen?", "/stats/replication")]
SPREAD_FACTS = [f"kind {d(1)}", d(S.MONTH), "live arrivals at this host only"]


def spread_answer():
    b34 = SPREAD[3]
    return ST.answer([
        dict(label=f"Events with a live arrival on 2 relays or more, {d(S.MONTH)}", num=W.big(sum(b[2] for b in BANDS)),
             lines=[f"{n(sum(b[2] for b in BANDS))} events of kind {d(1)}"]),
        dict(label="Half of the events on 3 to 4 relays, within", num=q(f"{bounds(nearest(b34, .5))[1]:,}", "ms"),
             lines=[f"the bucket {bound_cell(nearest(b34, .5))}"]),
        dict(label="95 % of them, within", num=q(f"{bounds(nearest(b34, .95))[1]:,}", "ms"),
             lines=[f"the bucket {bound_cell(nearest(b34, .95))}"]),
    ], W.src(["bb.arrival_spread"], json=SPREAD_JSON, sql=SPREAD_SQL))


def spread_page():
    charts = W.group(
        "spread", "Events by spread, one chart per band", None,
        *[W.block(f"k{kb}", f"Band {d(kb)}: {words} relays", W.chart(f"an-spread-{kb}"),
                  aside=f"{n(total)} events", span=6, h=3) for kb, words, total, *_ in BANDS])
    bands = W.block("bands", "By band of the number of relays", spread_table(),
                    aside=f"kind {d(1)}{SEP}by <code>created_at</code>, {d(S.MONTH)}", span=12,
                    source=W.src(["bb.arrival_spread"], json=SPREAD_JSON, sql=SPREAD_SQL))
    form = ST.change_block("/stats/arrival-spread", spread_fields(), month_links("/stats/arrival-spread", "&kinds=1"), span=12)
    return ST.qpage("stats-arrival-spread.html", "/stats/arrival-spread", SPREAD_Q, "speed", json=SPREAD_JSON,
                    cli=f"bigbrotr stats {SPREAD_CLI}", facts=SPREAD_FACTS, answer_=spread_answer(), meaning_=SPREAD_MEANING,
                    main=[bands, form], extra=charts, how=SPREAD_HOW, how_more=how_more("arrival-spread"),
                    use_=use("arrival-spread", "2026-11, kinds 1", "params none", SPREAD_CLI, SPREAD_JSON, True, sql=SPREAD_SQL),
                    related_=SPREAD_RELATED,
                    description=(f"Kind 1, {S.MONTH}: the time from the first to the last live arrival of an event across "
                                 f"relays, per band of the number of relays. Data to {S.COMPLETE_TO}."))


# ---------------------------------------------------------------- spot checks: what a relay answered when asked again by id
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
IDC_RELAYS = 214                 # relays with at least one spot check in 2026-11: the rows of the document, of all pages
IDC_JSON = "/v1/stats/spot-checks?month=2026-11"
IDC_SQL = ("SELECT relay_url, claim, countIf(outcome = 'served') AS served,\n"
           "       countIf(outcome = 'not_served') AS not_served, countIf(outcome = 'not_checkable') AS not_checkable\n"
           "FROM bb.spot_check\nWHERE asked_at >= '2026-11-01' AND asked_at < '2026-12-01'\n"
           "GROUP BY relay_url, claim\nORDER BY relay_url, claim;")


def sort_key(r):
    """sort=not_served_rate, the default: highest first; a rate that is null sorts last, then relay (api.md#res-stats)."""
    return (r[3] is None, -(r[3] or 0), r[0])


def idc_cols(first):
    """The columns of the two rates, on /stats/spot-checks (first: the relay) and on the relay page (first: the month).
    Each claim has two columns and says its name in each head, so a head never comes twice and the list form reads
    alone. A rate has its counts under it, in the same cell."""
    # in the list form every cell starts its own line: a rate has its count under it, so two cells never share a line
    return [first, C("Announced: not served", "num", br=True), C("Announced: not checkable", "num", br=True),
            C("Claimed absent: served by id", "num", br=True), C("Claimed absent: not checkable", "num", br=True)]


def rate_cell(served, not_served, rate_, num):
    """A rate (or the words "fewer than 20 answers") and, under it, the count it is made of: "18 of 348 answers"."""
    return f'{pct_or(served, not_served, rate_)}<span class="why">{of(num, served + not_served)} answers</span>'


def idc_cells(an, ca):
    ar, cr = rate(an[0], an[1], an[1]), rate(ca[0], ca[1], ca[0])
    return [rate_cell(an[0], an[1], ar, an[1]), n(an[2]), rate_cell(ca[0], ca[1], cr, ca[0]), n(ca[2])]


CLAIMED = '<span class="nowrap">claimed absent: served by id</span>'     # a link never breaks inside its words


def idc_table(rows):
    out = [[host(u), *idc_cells(an, ca)] for u, an, ca, _, _ in rows]
    sort = (f'Order <code>sort</code>: <b>announced: not served</b> <code>not_served_rate</code>, highest first, '
            f'“fewer than 20 answers” last, then relay{SEP}'
            f'{a("/stats/spot-checks?month=2026-11&sort=served_rate", CLAIMED)} <code>served_rate</code>{SEP}'
            f'{a("/stats/spot-checks?month=2026-11&sort=relay", "relay")} <code>relay</code>')
    last = rows[-1]
    nxt = f"/stats/spot-checks?month=2026-11&cursor={W.cursor([last[3], last[0]], 'month=2026-11&sort=not_served_rate')}"
    return (W.say(sort)
            + W.table(idc_cols(C("Relay", "key")), out, size="wide", dense=True)
            + W.pager(f"relays {d(1)} to {d(len(rows))} of {n(IDC_RELAYS)} with spot checks in {d(S.MONTH)}", nxt))


IDC_Q = "What do relays answer when asked again by id?"
IDC_MEANING = "What a relay did when a spot check asked it for an id by id."
IDC_HOW = [
    "A spot check is a request by id that tests a claim of a history session. Its outcome is <code>served</code>, "
    "<code>not_served</code> or <code>not_checkable</code>: the relay closed, timed out or rate-limited the check.",
    "Two rates, never one. “Announced: not served” is of the claim <code>announced</code>: the relay listed the id in "
    "its NIP-77 set and did not give the event when asked by id. “Claimed absent: served by id” is of the claims "
    "<code>known</code> and <code>elsewhere</code>: a walk or the set said “not here”, and the relay gave the event "
    "when asked by id. Only <code>served</code> carries information there: most such ids are gone or were never sent "
    "to the relay.",
    f"A rate needs at least {n(20)} classified answers (served and not served). With fewer it reads “fewer than 20 "
    "answers”, never a rate of 0. The answers that could not be checked stand beside each rate.",
    "The month is the month in which the check asked. No spot check asks for an event of a restricted kind.",
    "The checks are those of this installation: another installation asks other ids.",
]
IDC_RELATED = [("What do relays do with a deletion request?", "/stats/deletion-compliance"),
               ("Which events does no audited holder still have?", "/stats/no-holder-left"),
               ("Why did events go from relays?", "/stats/gone")]


def idc_page():
    fields = [W.field("month", "Asked in", value="2026-11"),
              W.field("relay", "Only this", placeholder="wss://relay.damus.io", wide=True),
              W.field("min_answers", "Answers for a rate", placeholder="20", hint="served plus not served"),
              ST.as_of_field()]
    rows = sorted(IDC_ROWS, key=sort_key)
    tiles = ST.answer([
        dict(label=f"Relays asked again by id, {d(S.MONTH)}", num=n(IDC_RELAYS),
             lines=["each with its two rates, never pooled", f"a rate from {n(20)} classified answers"]),
    ], W.src(["bb.spot_check"], json=IDC_JSON, sql=IDC_SQL))
    table = W.block("relays", f"By relay, asked in {d(S.MONTH)}", idc_table(rows),
                    aside="spot checks of the history sessions", span=12,
                    source=W.src(["bb.spot_check"], json=IDC_JSON, sql=IDC_SQL))
    form = ST.change_block("/stats/spot-checks", fields, month_links("/stats/spot-checks"), span=12)
    return ST.qpage("stats-spot-checks.html", "/stats/spot-checks", IDC_Q, "removal", json=IDC_JSON,
                    cli="bigbrotr stats spot-checks --month 2026-11",
                    facts=[f"asked in {d(S.MONTH)}", f"<code>min_answers</code> {d(20)}"],
                    answer_=tiles, meaning_=IDC_MEANING, main=[table, form], how=IDC_HOW, how_more=how_more("id-checks"),
                    use_=use("spot-checks", "2026-11", "min_answers 20", "spot-checks --month 2026-11", IDC_JSON, True, sql=IDC_SQL),
                    related_=IDC_RELATED,
                    description=(f"What {IDC_RELAYS} relays answered in {S.MONTH} when asked again by id: two rates per relay, "
                                 f"each with its counts. Data to {S.COMPLETE_TO}."))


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
          "WHERE month = '2026-11-01'\nORDER BY told DESC;")
def dc_cols(first):
    """The columns of deletion compliance, on /stats/deletion-compliance (first: the relay) and on the relay page."""
    return [first, C("Kind", "val", k="kind", r=True), C("Told", "num"), C("Still served", "num", k="still served"),
            C("Still announced", "num", k="still announced"), C("Removed", "num"), C("Unknown", "num")]


def dc_rows(rows, public=False):
    """public: an anonymous reader gets no count of a withheld kind per relay: the words stand in their place."""
    out = []
    for u, k, told, ss, sa, rm, unk in rows:
        if public and withheld(k):
            out.append([host(u), d(k), W.unknown(S.WITHHELD_WORDS), "", "", "", ""])
        else:
            out.append([host(u), d(k), n(told), n(ss), n(sa), n(rm), n(unk)])
    return out


def dc_form():
    return [W.field("month", "Targets created in", value="2026-11"),
            W.field("relay", "Only this", placeholder="wss://relay.damus.io", wide=True),
            W.field("kinds", "Only these", placeholder="1,7", hint="the kind of the target")]


DC_Q = "What do relays do with a deletion request?"
DC_CLI = "deletion-compliance --month 2026-11"
DC_MEANING = ("For each valid deletion request and each relay that held a target before the request reached it: what "
              "the relay did after it.")
DC_RELAYS = len({r[0] for r in DC})
DC_HOW = [
    "A row counts the targets of deletion and vanish requests on one relay, by the kind of the target and the month of "
    "its <code>created_at</code>. Only the targets of the request's own author count.",
    "Told: the relay held the target before the request reached it, and has a sighting of the request. It is the "
    "denominator. A relay that never received the request cannot comply with it: it is not in the table.",
    f"The classes say what was seen at least {q(1, 'h')} after the request reached the relay. Still served: a spot "
    "check asked for the target by id and the relay gave it. Still announced: an audit found the target still in the "
    "relay's NIP-77 set; on a NIP-77 relay without a spot check the answer is “still announced”, never “still "
    "served”. Removed: the check was not served, or an audit found the event gone, or the relay's horizon is above "
    "it. Unknown: nothing seen.",
    f"Every target of a restricted kind stays unknown: no audit asks for it. A count of a withheld kind on one relay is "
    f"{S.WITHHELD_WORDS}.",
    LAST_STATE,
    "The relays are those that this installation collects from, as it saw them.",
]
DC_RELATED = [("How many deletion requests are there?", "/stats/deletions"),
              ("What do relays answer when asked again by id?", "/stats/spot-checks"),
              ("Which events does no audited holder still have?", "/stats/no-holder-left")]
DC_FACTS = [f"targets of {d(S.MONTH)}", f"requests of kinds {d(5)} and {d(62)}", LATEST]


def dc_answer():
    return ST.answer([dict(label=f"Relays told of a deletion request, {d(S.MONTH)}", num=n(DC_RELAYS),
                           lines=[f"{n(len(DC))} rows by relay and kind", "each relay with its own denominator"])],
                     W.src(["bb.deletion_compliance"], json=DC_JSON, sql=DC_SQL))


def dc_page():
    table = W.block(
        "relays", f"By relay and kind, targets of {d(S.MONTH)}",
        W.table(dc_cols(C("Relay", "key")), dc_rows(DC, public=True), size="mid", dense=True),
        aside=f"{n(len(DC))} rows", span=12,
        source=W.src(["bb.deletion_compliance"], json=DC_JSON, sql=DC_SQL))
    form = ST.change_block("/stats/deletion-compliance", dc_form(), month_links("/stats/deletion-compliance"), span=12,
                           note="No <code>as_of</code>: this table keeps only its last state.")
    return ST.qpage("stats-deletion-compliance.html", "/stats/deletion-compliance", DC_Q, "removal", json=DC_JSON,
                    cli=f"bigbrotr stats {DC_CLI}", facts=DC_FACTS, answer_=dc_answer(), meaning_=DC_MEANING,
                    main=[table, form], how=DC_HOW, how_more=how_more("deletion-compliance"),
                    use_=use("deletion-compliance", "2026-11", "params none", DC_CLI, DC_JSON, False, sql=DC_SQL),
                    related_=DC_RELATED,
                    description=(f"What {DC_RELAYS} relays did with the targets of deletion requests, {S.MONTH}: still served, "
                                 f"still announced, removed, unknown. Data to {S.COMPLETE_TO}."))


def dc_as_of_page():
    """422: a month table has no as_of (api.md#cut). The problem links the section of its table, never a recipe."""
    json = "/v1/stats/deletion-compliance?month=2026-11&as_of=2026-10-31"
    note = W.notice("err", "Not kept per insert day",
                    "Deletion compliance keeps only its last state, so it cannot show the numbers as they were on "
                    f"{W.day('2026-10-31')}. The last state answers without <code>as_of</code>: "
                    f"{a('/stats/deletion-compliance', 'the same question now')}.",
                    f"{computed('deletion-compliance', 'How the table is computed')}. No SQL recipe gives it at an "
                    "earlier cut.",
                    ways=["bigbrotr stats deletion-compliance --month 2026-11"], sr="Refused")
    form = ST.change_block("/stats/deletion-compliance", dc_form(), span=12)
    return ST.qpage("stats-deletion-compliance-as-of.html", "/stats/deletion-compliance?month=2026-11&as_of=2026-10-31",
                    DC_Q, "removal", json=json, cli=None, facts=DC_FACTS[:2], complete_words=LATEST,
                    note=note + http(422, "invalid-filter", "not kept per insert day"), main=[form], csv=False,
                    status=422, state="422 invalid-filter: a month table has no as_of")


def dc_meta_page():
    note = W.notice("note", f"Not measured by this installation: kinds {d(5)} and {d(62)} are stored at level "
                            "<code>meta</code>",
                    "Deletion compliance needs the tags of the requests, which name the targets. At level "
                    "<code>meta</code> a request is kept without its tags, so no target is known and no relay can be "
                    "judged. It is not a count of 0.",
                    f"To measure it: raise kinds {d(5)} and {d(62)} to <code>lean</code> in <code>[collect.kinds]</code> "
                    "and restart collect; requests stored from then on keep their tags. <code>refetch</code> then brings "
                    "the tags of the requests already stored, and the next monthly run counts them.",
                    ways=['[collect.kinds] "5" = "lean"', '[collect.kinds] "62" = "lean"', "bigbrotr config check",
                          RESTART, "bigbrotr refetch --kind 5", "bigbrotr refetch --kind 62"])
    form = ST.change_block("/stats/deletion-compliance", dc_form(), span=12)
    return ST.qpage("stats-deletion-compliance-meta.html", "/stats/deletion-compliance", DC_Q, "removal", json=DC_JSON,
                    cli=f"bigbrotr stats {DC_CLI}", facts=DC_FACTS, note=note, meaning_=DC_MEANING, main=[form],
                    how=DC_HOW, how_more=how_more("deletion-compliance"), related_=DC_RELATED, public=False,
                    state="kinds 5 and 62 stored at level meta")


# ---------------------------------------------------------------- no audited holder still has it
# month: events (with a holder), not_audited, caused, none_left; kind 1
NHL = {"2026-06": (11_402_117, 4_904_330, 288_117, 1_204), "2026-07": (12_880_204, 4_402_881, 301_446, 1_660),
       "2026-08": (13_604_118, 3_880_402, 330_204, 2_014), "2026-09": (14_102_330, 2_904_117, 352_880, 2_406),
       "2026-10": (14_880_442, 2_402_118, 381_904, 2_880), "2026-11": (15_102_330, 1_904_226, 402_117, 3_118)}
# kind: events (with a holder), not_audited, caused, none_left; 2026-11. Kind 1 is the row of NHL, in the SQL order.
NHL_KINDS = sorted([(1, *NHL[S.MONTH]), (7, 23_880_117, 3_402_881, 611_204, 4_402), (6, 2_198_330, 290_117, 41_204, 612),
                    (30023, 18_402, 2_104, 6_880, 4), (0, 1_102_446, 140_330, 980_117, 0)], key=lambda r: -r[1])
NHL_JSON = "/v1/stats/no-holder-left?since=2026-06&until=2026-11&kinds=1"
NHL_SQL = ("SELECT month, kind, events, not_audited, caused, none_left\nFROM bb.no_holder_left\n"
           "WHERE month >= '2026-06-01' AND month <= '2026-11-01' AND kind = 1\nORDER BY month;")
NHL_MEANING = ("Events that are gone from every relay seen holding them, each holder audited after its first sighting "
               "there.")
OUTSIDE = "Relays outside this installation may still hold these events."
PROV_ON = ["2026-09", "2026-10", "2026-11"]          # the months with provenance, on the provenance page


def nhl_form():
    return [W.field("since", "Created from", value="2026-06"), W.field("until", "Created to", value="2026-11"),
            W.field("month", "Only one", placeholder="2026-11"), W.field("kinds", "Only these", value="1")]


NHL_Q = "Which events does no audited holder still have?"
NHL_CLI = "no-holder-left --since 2026-06 --until 2026-11 --kinds 1"
NHL_FACTS = [f"kind {d(1)}", f"{d('2026-06')} to {d(S.MONTH)}", LATEST]
NHL_HOW = [
    "A holder of an event is a relay with a sighting of it. An event counts here only when every holder was audited "
    "after its first sighting there, and every audit found the event gone with no stated cause.",
    "Gone for a stated cause (retention, a newer version, a deletion, an expiry) is out of the set. Not audited: a "
    "holder had no audit after its first sighting there, so nothing is known: it is not a count of events that are "
    "still held.",
    f"Left out: the restricted kinds, which no audit marks gone. Kind {d(0)} is replaceable: an older version that a "
    "relay drops is superseded, a stated cause.",
    "The month is the month of <code>created_at</code>. " + LAST_STATE,
    OUTSIDE + " The holders are relays that this installation collects from.",
]
NHL_RELATED = [("Why did events go from relays?", "/stats/gone"), ("What do relays do with a deletion request?", "/stats/deletion-compliance"),
               ("On how many relays was each event seen?", "/stats/replication")]


def nhl_answer():
    m11, m10 = NHL[S.MONTH], NHL[ST.PREV]
    return ST.answer([
        dict(label=f"No audited holder still has it, {d(S.MONTH)}", num=n(m11[3]),
             lines=[f"of {n(m11[0])} kind {d(1)} events with a holder", ST.before(n(m10[3]))]),
        dict(label="Not audited", num=n(m11[1]), lines=["a holder had no audit after its first sighting", "unknown, not held"]),
        dict(label="Gone for a stated cause", num=n(m11[2]), lines=["retention, superseded, deleted, expired", "out of the set"]),
    ], W.src(["bb.no_holder_left"], json="/v1/stats/no-holder-left?month=2026-11&kinds=1",
             sql="SELECT events, none_left, caused, not_audited\nFROM bb.no_holder_left\nWHERE month = '2026-11-01' AND kind = 1;"))


def nhl_page(prov=None):
    """The page; prov: the months with provenance (the state "provenance off, then on"), None: every month."""
    chart = ST.chart_block(
        "months", f"Events that no audited holder still has, per month", "an-nhl-provenance" if prov else "an-nhl-month",
        denom=OUTSIDE,
        aside=f"kind {d(1)}{SEP}by <code>created_at</code> month{SEP}" + (
            f"provenance recorded for {n(len(prov))} of {n(len(NHL))} months" if prov else f"{d('2026-06')} to {d(S.MONTH)}"),
        charts=CHARTS, api=API)
    kinds = W.block(
        "kinds", f"By kind, {d(S.MONTH)}",
        W.table([C("Kind", "key"), C("Events with a holder", "num"),
                 C("No audited holder has it", "num", br=True), C("Gone for a stated cause", "num"),
                 C("Not audited", "num")],
                [[a(f"/kinds/{k}", d(k)), n(ev), n(nl), n(ca), n(na)] for k, ev, na, ca, nl in NHL_KINDS], size="wide", dense=True),
        span=12,
        source=W.src(["bb.no_holder_left"], json="/v1/stats/no-holder-left?month=2026-11",
                     sql="SELECT kind, events, none_left, caused, not_audited\nFROM bb.no_holder_left\n"
                         "WHERE month = '2026-11-01'\nORDER BY events DESC;"))
    note = W.notice("note", f"Provenance recorded for {n(len(prov))} of {n(len(NHL))} months",
                    f"Provenance was <code>off</code> until {W.day('2026-08-31')} and is <code>all</code> from "
                    f"{W.day('2026-09-01')}. A holder is a relay with a sighting, so the months before have no holder "
                    f"to audit: they are not recorded, hatched, never 0. {d(S.MONTH)} is recorded: its numbers are "
                    "below.") if prov else ""
    form = ST.change_block("/stats/no-holder-left", nhl_form(),
                           ST.periods("/stats/no-holder-left", [("last month", "month=2026-11&kinds=1", False),
                                                                ("6 months", "since=2026-06&until=2026-11&kinds=1", True),
                                                                ("12 months", "since=2025-12&until=2026-11&kinds=1", False)]),
                           note="No <code>as_of</code>: this table keeps only its last state.")
    return ST.qpage("stats-no-holder-left-provenance.html" if prov else "stats-no-holder-left.html", "/stats/no-holder-left",
                    NHL_Q, "removal", json=NHL_JSON, cli=f"bigbrotr stats {NHL_CLI}", facts=NHL_FACTS, note=note,
                    answer_=nhl_answer(), meaning_=NHL_MEANING, main=[chart, form], details=[kinds], how=NHL_HOW,
                    how_more=how_more("no-holder-left"),
                    use_=use("no-holder-left", "2026-06..2026-11, kinds 1", "params none", NHL_CLI, NHL_JSON, False, sql=NHL_SQL),
                    related_=NHL_RELATED, public=not prov, state="provenance off, then on" if prov else None,
                    description=(f"Kind 1, {S.MONTH}: {NHL[S.MONTH][3]:,} events that no audited holder still has. Relays "
                                 f"outside this installation may still hold them. Data to {S.COMPLETE_TO}."))


def nhl_provenance_page():
    return nhl_page(PROV_ON)


# ---------------------------------------------------------------- author-selective absence
EXPLANATIONS = [
    "The author's client may not have sent the events to this relay.",
    "The relay may admit writes per author: payment, allow lists, proof of work, NIP-70 protected events, size, rate "
    "or clock limits.",
    "A removal can have a cause that no event records.",
]
# (relay, kind, expected, refused_or_never, removed, audited, stated_limit): every row of 2026-11 (the page has no
# pager), in the order of the SQL; the relay page takes the rows of its relay from here
SA = sorted([("wss://relay.damus.io", 7, 1_102_881, 4_402, 11, 1_054_220, None),
             ("wss://relay.damus.io", 1, 412_330, 1_204, 38, 398_117, None),
             ("wss://relay.primal.net", 1, 401_226, 9_104, 210, 388_330, None),
             ("wss://nos.lol", 1, 380_117, 2_880, 0, 371_402, None),
             ("wss://relay.nostr.band", 1, 202_117, 18_402, 1_204, 120_881, None),
             ("wss://relay.snort.social", 1, 120_447, 611, 2, 118_204, None),
             ("wss://relay.damus.io", 6, 88_402, 310, 0, 86_117, None),
             ("wss://nostr.mom", 1, 58_330, 902, 0, 57_118, None),
             ("wss://relay.damus.io", 0, 40_117, 88, 0, 39_880, None)], key=lambda r: -r[2])
SA_LIMITED = [("wss://nostr.wine", 1, 61_204, 22_117, 0, 0, "payment_required")]
# (relay, author hex, kind, expected, days, refused_or_never, removed, audited); each author has its npub, for its link
SA_NPUB = {S.PUBKEY: S.NPUB, **{h: p for p, h in (S.npub_of("selective-absence-a"), S.npub_of("selective-absence-b"))}}
SA_AUTH = [("wss://relay.primal.net", S.npub_of("selective-absence-a")[1], 1, 64, 11, 61, 0, 60),
           ("wss://relay.nostr.band", S.npub_of("selective-absence-b")[1], 1, 41, 9, 38, 1, 30),
           ("wss://relay.damus.io", S.PUBKEY, 1, 22, 6, 20, 1, 21)]
SA_JSON = "/v1/stats/selective-absence?month=2026-11"
SA_SQL = ("SELECT relay_url, kind, expected, refused_or_never, removed, audited,\n"
          "       (refused_or_never + removed) / nullIf(expected, 0) AS missing_share\nFROM bb.selective_absence\n"
          "WHERE month = '2026-11-01'\nORDER BY expected DESC;")
SA_AUTH_SQL = ("SELECT relay_url, author, kind, expected, days, refused_or_never, removed, audited\n"
               "FROM bb.selective_absence_author\nWHERE month = '2026-11-01' AND expected >= 20 AND days >= 5\n"
               "  AND (refused_or_never + removed) >= 0.9 * expected\nORDER BY relay_url;\n"
               "-- the relay share below 0.1: join bb.selective_absence on (month, relay_url, kind),\n"
               "-- with (refused_or_never + removed) / expected < 0.1")


def of(v, total):
    return f'{n(v)} <span class="unit">of</span> {n(total)}'


def removed_cell(rm, aud):
    return W.unknown("not audited") if aud == 0 else of(rm, aud)


def missing_share(exp, ron, rm):
    """missing_share of the document: (refused_or_never + removed) / expected, the share that relay_share bounds."""
    return W.unknown("nothing expected") if exp == 0 else W.pct((ron + rm) / exp)


def sa_rows(rows):
    return [[host(u), d(k), n(exp), n(ron), removed_cell(rm, aud), missing_share(exp, ron, rm)]
            for u, k, exp, ron, rm, aud, _ in rows]


# Missing has Expected beside it, so it is a count; Removed has its own denominator, the audited events
SA_COLS = [C("Relay", "key"), C("Kind", "val", k="kind", r=True), C("Expected", "num"),
           C("Missing, never or refused", "num", k="never or refused"), C("Removed, of audited", "num", k="removed"),
           C("Missing share <code>missing_share</code>", "num", k="missing share")]
SA_MEANING = ("Events that a relay was expected to hold and does not, counted per relay and kind and per relay, author "
              "and kind.")


def explanation_items():
    """The `explanations` of the document, in its order, printed unchanged (api.md: `explanations`)."""
    return '<ol class="explain-list">' + "".join(f"<li>{esc(e)}</li>" for e in EXPLANATIONS) + "</ol>"


def explanations_block():
    """The list of other explanations, under the heading and before the first number."""
    return (f'<section class="explain" aria-labelledby="h-explain"><h2 id="h-explain">Other explanations of a missing event</h2>'
            + explanation_items() + "</section>")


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
                   '<ol class="rules">' + "".join(f"<li>{r}</li>" for r in rules) + "</ol>", span=12)


def authors_table(rows):
    out = []
    for u, pk, k, exp, days, ron, rm, aud in rows:
        out.append([host(u), a(f"/authors/{SA_NPUB[pk]}", W.short(pk)), d(k), of(ron, exp), n(days), removed_cell(rm, aud)])
    return W.table([C("Relay", "key"), C("Author", "val"), C("Kind", "val", k="kind", r=True),
                    C("Missing, of expected", "num", k="missing"), C("Days", "num", k="distinct days"),
                    C("Removed, of audited", "num", k="removed")], out, size="wide", dense=True)


def sa_form():
    return [W.field("month", "Created in", value="2026-11"),
            W.field("relay", "Only this", placeholder="wss://relay.damus.io", wide=True),
            W.field("kinds", "Only these", placeholder="1"),
            W.field("author_share", "Author share, at least", placeholder="0.9"),
            W.field("relay_share", "Relay share, below", placeholder="0.1")]


SA_Q = "Author-selective absence"
SA_CLI = "selective-absence --month 2026-11"
SA_FACTS = [d(S.MONTH), LATEST]
SA_HOW = [
    "A missing event is an event that a relay was expected to hold and was not seen holding: never or refused (no "
    "sighting on the relay inside the session window), or removed (the relay served it, then an audit found it gone "
    "with no cause). Removed counts only on audited relays, and its base is the expected events inside an audit.",
    "The missing share of a relay and kind is its missing events over its expected events. An author cell is one "
    f"relay, author and kind with at least {n(20)} expected events on at least {n(5)} distinct days, whose missing share "
    f"is at least {d('0.9')} while the relay's share for the kind is below {d('0.1')}. Twenty events on one day are one "
    "failure of one client, so the day count is part of the cell.",
    "A relay whose NIP-11 document states a payment, restricted writes or proof of work admits writes per author by "
    "its own rule: its missing events are shown apart, under the limit that it states.",
    f"A relay with no session that covered the month expects nothing. {LAST_STATE}",
    "This measurement cannot show why the events are missing: the other explanations stand under the title. "
    "BigBrotr never sends another person's event to a relay to learn its answer.",
]
SA_RELATED = [("What do relays answer when asked again by id?", "/stats/spot-checks"),
              ("What do relays do with a deletion request?", "/stats/deletion-compliance"),
              ("Which relays do authors declare?", "/stats/relay-lists")]


def sa_blocks(rows, limited, auth, coverage=None):
    per = W.block(
        "relays", f"By relay and kind, {d(S.MONTH)}",
        W.table(SA_COLS, sa_rows(rows), size="wide", dense=True)
        + f'<p class="denom">{coverage or ST.denom(S.MONTH)}</p>',
        span=12, source=W.src(["bb.selective_absence"], json=SA_JSON, sql=SA_SQL))
    lim = W.block(
        "limits", "Relays that state a limit",
        W.table(SA_COLS[:3] + [C("Stated limit <code>stated_limit</code>", "val", k="stated limit")] + SA_COLS[3:],
                [[host(u), d(k), n(exp), d(sl), n(ron), removed_cell(rm, aud), missing_share(exp, ron, rm)]
                 for u, k, exp, ron, rm, aud, sl in limited],
                size="wide", dense=True),
        span=12, source=W.src(["bb.selective_absence"], json=SA_JSON + "&relay=wss://nostr.wine",
                              words="the stated limit: the relay's current NIP-11 document")) if limited else ""
    cells = W.block(
        "authors", "Author cells",
        authors_table(auth)
        + W.cap("Each cell has the other explanations under the title."),
        span=12, source=W.src(["bb.selective_absence_author"], json=SA_JSON, sql=SA_AUTH_SQL)) if auth else ""
    return per, [lim, cells, expected_block()]        # the answer first, then what "expected" means


def sa_page():
    per, rest = sa_blocks(SA, SA_LIMITED, SA_AUTH)
    form = ST.change_block("/stats/selective-absence", sa_form(), month_links("/stats/selective-absence"), span=12,
                           note="No <code>as_of</code>: this table keeps only its last state.")
    return ST.qpage("stats-selective-absence.html", "/stats/selective-absence", SA_Q, "removal", json=SA_JSON,
                    cli=f"bigbrotr stats {SA_CLI}", facts=SA_FACTS, note=explanations_block(), meaning_=SA_MEANING,
                    main=[per, form], details=rest, how=SA_HOW, how_more=how_more("selective-absence"),
                    use_=use("selective-absence", "2026-11", "author_share 0.9 · relay_share 0.1", SA_CLI, SA_JSON, False, sql=SA_SQL),
                    related_=SA_RELATED,
                    description=(f"{S.MONTH}: events that a relay was expected to hold and does not, per relay and kind, with "
                                 f"the other explanations of a missing event. Data to {S.COMPLETE_TO}."))


LIST3 = ["wss://relay.example.org", "wss://nos.lol", "wss://relay.damus.io"]


def sa_list_page():
    note = W.notice("note", f"Nothing is expected: this installation collects a list of {n(3)} relays",
                    f"An event is expected on a relay only when at least {n(3)} other relays served it. Of the {n(3)} "
                    f"relays this installation collects, each has only {n(2)} others, so no event can be expected on "
                    "any of them. It is not a count of 0 missing events.",
                    f"To measure it: collect at least {n(4)} relays, by URL in <code>[collect] relays</code> or every "
                    "active relay of the registry, then restart collect and census. Sessions from then on count.",
                    ways=['[collect] relays = "discovered"', "bigbrotr config check",
                          "docker compose restart collect census"])
    rows = "".join(f"<li>{host(u)}</li>" for u in LIST3)
    lst = W.block("list", f"The {n(3)} relays this installation collects", f'<ul class="plain">{rows}</ul>'
                  + W.cap("A relay outside the list: not collected."), span=8,
                  source=W.src([], json="/v1/meta", words="the scope: <code>collection.scope</code> of the meta "
                                                           "document, not a table"))
    form = ST.change_block("/stats/selective-absence", sa_form())
    return ST.qpage("stats-selective-absence-list.html", "/stats/selective-absence", SA_Q, "removal", json=SA_JSON,
                    cli=f"bigbrotr stats {SA_CLI}", facts=[d(S.MONTH), f"of the {n(3)} relays this installation collects"],
                    note=note, meaning_=SA_MEANING,          # no event is expected here, so no missing event needs other explanations
                    main=[lst, form], how=SA_HOW, how_more=how_more("selective-absence"), related_=SA_RELATED, public=False,
                    state="a relay list of 3 relays in place of the registry")


# ---------------------------------------------------------------- arrival spread, not recorded
def spread_not_recorded_page():
    note = W.notice("note", f"Not recorded: provenance was off in {d(S.MONTH)}",
                    f"Provenance is <code>off</code> since {W.day('2026-10-14')}, so this installation keeps no sighting "
                    "and no arrival time: the spread of an event across relays was not recorded. It is not a spread of 0.",
                    "Turning provenance on records arrivals from the restart of collect on; it cannot bring back the "
                    "months before.",
                    ways=['[collect] provenance = "all"', "bigbrotr config check", RESTART])
    form = ST.change_block("/stats/arrival-spread", spread_fields(), span=12)
    return ST.qpage("stats-arrival-spread-not-recorded.html", "/stats/arrival-spread", SPREAD_Q, "speed", json=SPREAD_JSON,
                    cli=f"bigbrotr stats {SPREAD_CLI}", facts=SPREAD_FACTS, note=note, meaning_=SPREAD_MEANING, main=[form],
                    how=SPREAD_HOW, how_more=how_more("arrival-spread"), related_=SPREAD_RELATED, public=False,
                    state="provenance off for the month")


# ---------------------------------------------------------------- monitor only
def monitor_page():
    note = W.notice("note", "Not collected: this installation runs only the census",
                    "It checks relays and measures their health; it asks no relay for events, so no relay was seen "
                    "holding an event and none was audited. No number of this question exists here, not even 0. "
                    f"The relay pages ({a('/relays', 'relays')}) have the checks and the health. To count events, the "
                    "installation needs the collect role.",
                    ways=W.MONITOR_WAYS)
    return ST.qpage("stats-analytics-monitor-only.html", "/stats/no-holder-left", NHL_Q, "removal", json=NHL_JSON, cli=None,
                    facts=NHL_FACTS[:2], complete_words="not collected", note=note, meaning_=NHL_MEANING, how=NHL_HOW,
                    how_more=how_more("no-holder-left"), related_=NHL_RELATED, public=False, disabled=W.MONITOR_OFF,
                    state="monitor only (the same words on the five pages of v0.8)")


# ---------------------------------------------------------------- the questions at v0.8
def v08_rows():
    """The rows that v0.8 adds to the index of /stats (routes/stats.py, catalogue()): theme, address, question, the
    answer now, small series, change, question number of the statistics plan."""
    d11 = next(r for r in DC if r[0] == S.RELAY and r[1] == 1)
    m = d(S.MONTH)
    return [
        ("speed", "/stats/arrival-spread", "How long from the first relay to the last?",
         f"kind {d(1)}, {m}, {d(3)} to {d(4)} relays: half of the events within {bound_cell(nearest(SPREAD[3], .5))}", None, "", None),
        ("removal", "/stats/spot-checks", "What do relays answer when asked again by id?",
         f"asked in {m}: {n(IDC_RELAYS)} relays with spot checks", None, "", None),
        ("removal", "/stats/deletion-compliance", "What do relays do with a deletion request?",
         f"{m}, {host(S.RELAY)}, kind {d(1)}: {n(d11[5])} removed of {n(d11[2])} told", None, "", None),
        ("removal", "/stats/no-holder-left", "Which events does no audited holder still have?",
         f"{m}, kind {d(1)}: {n(NHL[S.MONTH][3])}; not audited {n(NHL[S.MONTH][1])}", None, "", None),
        ("removal", "/stats/selective-absence", "Author-selective absence",
         f"{m}: {n(len(SA_AUTH))} author cells pass the thresholds", None, "", None),
        ("protocol", "/stats/clients", "Which clients and bridges sign the events?",
         f"{W.pct(0.412)} of the notes of {m} state a client", None, "", "q-124"),
    ]


def index_page():
    """/stats at v0.8: the same catalogue, with the questions that the release adds in their themes."""
    return page("stats-v08.html", "/stats", "Statistics", ST.index_body(ST.catalogue() + v08_rows()), json="/v1/stats",
                cli="bigbrotr stats", state="the index at v0.8: six questions more, in their themes")


# ---------------------------------------------------------------- the relay page at v0.8
RJSON = "/v1/stats/spot-checks?relay=wss://relay.damus.io&since=2026-09&until=2026-11"
R_IDC = [("2026-09", (1_102, 2, 9), (1, 361, 7)), ("2026-10", (1_180, 6, 14), (3, 372, 11)),
         ("2026-11", IDC[0][1], IDC[0][2])]
# the months before 2026-11 are this page's own; the rows of 2026-11 are those of the statistics pages, by month and kind
R_DC = [("2026-09", 1, 1_204, 0, 30, 1_120, 54), ("2026-10", 1, 1_330, 2, 36, 1_230, 62)] + sorted(
    (S.MONTH, *r[1:]) for r in DC if r[0] == S.RELAY)
R_SA = [r[1:6] for r in SA if r[0] == S.RELAY]          # (kind, expected, refused_or_never, removed, audited), expected first


def relay_idc_block():
    rows = [[d(m), *idc_cells(an, ca)] for m, an, ca in R_IDC]
    return W.block(
        "spot-checks", "Spot checks",
        W.table(idc_cols(C("Month", "key")), rows, form="compare", dense=True)    # months × numbers: as Removals
        + W.cap(f"Two rates, never one; with fewer than {n(20)} classified answers a rate reads “fewer than 20 answers”.")
        + W.more(a("/stats/spot-checks", "The spot checks of every relay")),
        aside="asked again by id, after a history session", span=12,
        source=W.src(["bb.spot_check"], json=RJSON,
                     sql="SELECT toStartOfMonth(asked_at) AS month, claim, outcome, count() AS checks\nFROM bb.spot_check\n"
                         "WHERE relay_url = 'wss://relay.damus.io' AND asked_at >= '2026-09-01'\n"
                         "GROUP BY month, claim, outcome\nORDER BY month, claim, outcome;"))


def relay_dc_block():
    rows = [[d(m), d(k), n(t), n(ss), n(sa), n(rm), n(u)] for m, k, t, ss, sa, rm, u in R_DC]
    return W.block(
        "deletion-compliance", "Deletion compliance",
        W.table(dc_cols(C("Month", "key")), rows, form="compare", dense=True)     # months × numbers: as Removals
        + W.cap(f"Targets of requests that reached this relay, by the month of the target. Kind {d(1059)} is restricted: "
                "its targets stay unknown.")
        + W.more(a("/stats/deletion-compliance", "Deletion compliance of every relay")),
        aside="latest state", span=12,
        source=W.src(["bb.deletion_compliance"], json="/v1/stats/deletion-compliance?relay=wss://relay.damus.io&since=2026-09&until=2026-11",
                     sql="SELECT month, kind, told, still_served, still_announced, removed,\n"
                         "       told - still_served - still_announced - removed AS unknown\nFROM bb.deletion_compliance\n"
                         "WHERE relay_url = 'wss://relay.damus.io' AND month >= '2026-09-01'\nORDER BY month, kind;"))


def relay_sa_block():
    rows = [[d(k), n(exp), n(ron), removed_cell(rm, aud)] for k, exp, ron, rm, aud in R_SA]
    u, pk, k, exp, days, ron, rm, aud = next(r for r in SA_AUTH if r[0] == S.RELAY)
    cell = (f'<p class="cell-h">One author cell passes the thresholds: {a(f"/authors/{S.NPUB}", W.short(pk))}, <span class="nowrap">kind {d(k)}</span>: '
            f"{of(ron, exp)} expected events missing, never or refused, on {n(days)} distinct days; removed "
            f"{of(rm, aud)} audited.</p>"
            + '<p class="cell-h">Other explanations of a missing event:</p>' + explanation_items())
    return W.block(
        "selective-absence", "Selective absence",
        W.table([C("Kind", "key"), C("Expected", "num"), C("Missing, never or refused", "num", k="never or refused"),
                 C("Removed, of audited", "num", k="removed")], rows, size="mid", dense=True)
        + cell
        + W.cap(f"Stated limits: none. The NIP-11 document of {W.at(NIP11_AT)} states no payment, restricted "
                "writes, proof of work or size limit.")
        + W.more(a("/stats/selective-absence", "Author-selective absence of every relay")),
        aside=f"created {d(S.MONTH)}", span=12,
        source=W.src(["bb.selective_absence", "bb.selective_absence_author"],
                     json="/v1/stats/selective-absence?relay=wss://relay.damus.io&month=2026-11",
                     sql="SELECT kind, expected, refused_or_never, removed, audited\nFROM bb.selective_absence\n"
                         "WHERE relay_url = 'wss://relay.damus.io' AND month = '2026-11-01'\nORDER BY expected DESC;"))


def relay_page():
    body = (R.header(S.RELAY, R.damus_facts(), "/v1/stats/relays/wss/relay.damus.io", answer=R.damus_answer())
            + R.figures() + R.tabs("collection")
            # the Collection tab of relay-collection.html; the three blocks of v0.8 come after Removals
            + W.grid(R.removals_block(), relay_idc_block(), relay_dc_block(), relay_sa_block(), R.delay_block(), R.history_block()))
    return page("relay-analytics.html", f"{R.BASE}?view=collection", "Collection of relay.damus.io", body, place="Relays",
                json="/v1/stats/relays/wss/relay.damus.io",
                cli="bigbrotr stats relay wss://relay.damus.io", state="the tab Collection at v0.8, with its three new blocks")


# ---------------------------------------------------------------- the charts of these pages
CHARTS = {f"an-spread-{kb}": {"form": "hbars", "src": ["bb.arrival_spread"], "asof": S.AS_OF, "src_line": False,
                              "data": {"rows": band_rows(kb), "what": f"Events by arrival spread, band {kb}",
                                       # the words of the six charts are said once, in the intro of their group
                                       "above": f"events by spread across {words} relays; this band's own scale; "
                                                f"kind 1, created {S.MONTH}",
                                       "tip": "events", "col_label": "Spread", "col_value": "Events"}}
          for kb, words, *_ in BANDS}


def nhl_more(prov=None):
    """The other fields of each month, in the numbers of the chart: the chart draws none_left, the table has all four."""
    def col(i):
        return [NHL[m][i] if prov is None or m in prov else None for m in NHL]
    return [("Events with a holder", col(0)), ("Gone for a stated cause", col(2)), ("Not audited", col(1))]


HOLDER = ("a holder is a relay with a sighting of the event; an event counts only when every holder was audited after its "
          "first sighting there and its latest audit found the event gone with no cause")


CHARTS["an-nhl-month"] = {"form": "hbars", "src": ["bb.no_holder_left"], "asof": S.AS_OF, "src_line": False,
                          "data": {"rows": [(m, NHL[m][3], None, None) for m in NHL], "more": nhl_more(),
                                   "what": "Events no audited holder still has, per month",
                                   "above": "kind 1 events per `created_at` month whose every holder, audited, no longer has them",
                                   "below": HOLDER,
                                   "tip": "events", "col_label": "Month", "col_value": "No audited holder has it"}}
CHARTS["an-nhl-provenance"] = {"form": "hbars", "src": ["bb.no_holder_left"], "asof": S.AS_OF, "src_line": False,
                               "data": {"rows": [(m, NHL[m][3] if m in PROV_ON else None, None if m in PROV_ON else "nr", None)
                                                 for m in NHL], "more": nhl_more(PROV_ON),
                                        "what": "Events no audited holder still has, per month",
                                        "above": "kind 1 events per `created_at` month; hatched: not recorded, provenance was off",
                                        "below": HOLDER,
                                        "tip": "events", "col_label": "Month", "col_value": "No audited holder has it"}}
# the JSON and SQL of each chart (charts.py reads API through chart_data): its source line links them
API = {f"an-spread-{kb}": (SPREAD_JSON, "SELECT from_ms, to_ms, sum(events) AS events\nFROM bb.arrival_spread\n"
                                        f"WHERE month = '2026-11-01' AND kind = 1 AND k_band = {kb}\n"
                                        "GROUP BY from_ms, to_ms\nORDER BY from_ms;")
       for kb, *_ in BANDS}
API["an-nhl-month"] = API["an-nhl-provenance"] = (NHL_JSON, NHL_SQL)


def pages():
    return [spread_page(), idc_page(), dc_page(), nhl_page(), sa_page(), index_page(), relay_page(),
            spread_not_recorded_page(), nhl_provenance_page(), dc_meta_page(), sa_list_page(), monitor_page(),
            dc_as_of_page()]
