"""The pages and blocks of v0.10 (web.md#stats, #relay-list, #relay, #author, #rank).

Files of reach, zaps and the author's rank: stats-relay-reach.html (`/stats/relay-reach`), stats-relay-reach-list.html
(a relay list in place of the registry), stats-relay-reach-census-off.html (the census is off), stats-zaps.html
(`/stats/zaps`), stats-zaps-skip.html (kind 9735 not collected), relays-reach.html (the relay list with "reach 30 d"),
relay-reach.html (the relay page with "Reach, 30 days"), author-rank.html (the author page with "Rank and counts" and
"Follows gained and lost"), author-rank-no-seeds.html (no `[rank] seeds`), author-rank-over-bound.html (the follow
graph over the memory bound).
"""
import hashlib
import re

import sample as S
import web as W
from routes import analytics as AN
from routes import author as AU
from routes import relay as RL
from routes import relays as RS
from routes import stats as ST
from web import C, SEP, a, d, n, q


# ---- reach, zaps, the author's rank and follows

# ---------------------------------------------------------------- reach: the parts
RELEASE = "0.10.0"                         # reach, zaps and the author rank arrive in v0.10
REACH_JSON = "/v1/stats/relay-reach?days=30&min_checks=5&network=clearnet"
REACH_CLI = "bigbrotr stats relay-reach --days 30 --min-checks 5 --network clearnet"
REACH_ROW = {r[0]: r for r in S.REACH + S.REACH_TOR}
MIN_CHECKS = 5
CLEARNET = dict((x[0], x[1]) for x in S.NETWORKS)["clearnet"]
MEASURED = CLEARNET - 17                    # the clearnet relays with 5 checks or more in the window
REACH_DOCS = W.doc("statistics#relay-reach")
# the `meaning` of the document (api.md#res-stats): the sentence of statistics.md#relay-reach
REACH_MEANING = ("Two numbers per relay, each from this installation, never combined into one score: the reachable "
                 "share, the reachable time over the measured time, and latency, the median of the census "
                 "<code>open</code> and <code>read</code> times of the days, compared only between relays of one network.")
CENSUS_OFF, CENSUS_WAYS = RS.CENSUS_OFF, RS.CENSUS_WAYS


def hnum(v):
    """Hours from the seconds of the document: whole hours stay whole, else one decimal."""
    return f"{v:,.0f}" if v == int(v) else f"{v:,.1f}"


def hours(v, dec=None):
    """dec: the decimals of a column; one form per column, so the points line up (in words: hnum)."""
    return q(hnum(v) if dec is None else f"{v:,.{dec}f}", "h")


def measured(r):
    return r[5] >= MIN_CHECKS


def availability(r):
    return r[1] / (r[1] + r[2])


def reach_order(rows):
    """The order of the items (api.md#res-stats): availability descending, then relay; a relay not measured comes last."""
    return sorted(rows, key=lambda r: (not measured(r), -availability(r) if measured(r) else 0, r[0]))


def share(r):
    """The reachable share; the hours that it rests on are the columns beside it. Under 5 checks "not measured"."""
    url, reach, unreach, unk, refused, checks = r[:6]
    if not measured(r):
        return W.unknown("not measured")
    return W.pct(availability(r))


def latency(ms):
    return q(f"{ms / 1000:.1f}", "s") if ms >= 1000 else q(ms, "ms")


# The words of the reach pages: "Reachable, 30 d", "of N h measured", "Open, median" and "Read, median", as on the relay
# page; the days (30) are in the title of the page and of the block. Read as a list, a row has fixed lines: the hours,
# the checks, the two medians, the latency values (a br cell takes its own line).
REACH_COLS = [C("Relay", "key"), C("Reachable, 30 d", "num", k="reachable, 30 d", r=True), C("Measured", "num", k="measured"),
              C("Unknown", "num", k="unknown"), C("Refused", "num", k="refused"), C("Checks", "num", k="checks", br=True),
              C("Open, median", "num", k="open, median"), C("Read, median", "num", k="read, median"),
              C("Latency values", "num", k="latency values", br=True)]


def reach_rows(rows):
    out = []
    # one form per column: one decimal in every cell of a column where one value has a half hour
    dec = [int(any(v != int(v) for v in vals)) for vals in zip(*[(r[1] + r[2], r[3], r[4]) for r in rows])] or [0, 0, 0]
    for r in rows:
        url, reach, unreach, unk, refused, checks, open_ms, read_ms, values = r
        cdn = (S.ROW.get(url) or {}).get("cdn")
        # "edge" stands before the number: the numbers stay aligned. The time is to the edge of the CDN, not to the relay.
        edge = '<span class="muted words">edge</span> ' if cdn else ""
        opened = f'<span class="nowrap">{edge}{latency(open_ms)}</span>' if cdn else latency(open_ms)
        out.append([RS.relay_cell(url), share(r), hours(reach + unreach, dec[0]), hours(unk, dec[1]),
                    hours(refused, dec[2]), n(checks),
                    opened, latency(read_ms), n(values)])
    return out


def reach_form(network="clearnet"):
    """The read parameters; the network is a row of links over the form, so the form only carries it."""
    return [W.field("days", "Last closed", value="30"),
            W.field("min_checks", "Fewest checks", value=str(MIN_CHECKS), hint="fewer: “not measured”"),
            f'<input type="hidden" name="network" value="{network}">']


def network_links(current="clearnet"):
    return W.filters([("network", [(nw, f"/stats/relay-reach?network={nw}", nw == current, k) for nw, k, _, _ in S.NETWORKS])],
                     label="Networks").replace('<dl class="filters"', '<dl class="filters periods"')


def reach_sql(network="clearnet"):
    return ("SELECT x.relay_url, x.reachable_s, x.unreachable_s, x.unknown_s, x.refused_s, x.reachable_share,\n"
            "       x.checks, x.open_p50_ms, x.read_p50_ms, x.latency_values\n"
            "FROM bb.relay_reach(days = 30) AS x\nJOIN bb.relay AS r ON r.url = x.relay_url\n"
            f"WHERE r.network = '{network}'\nORDER BY x.reachable_share DESC NULLS LAST, x.relay_url;")


REACH_PARAMS = "days 30 · min_checks 5 · network clearnet"     # params of the answer, every read parameter (api.md#cut)
REACH_Q = "How reachable are the relays?"
REACH_RELATED = [("How many relays answer, over time?", "/stats/relay-census"), ("Where do the relays answer from?", "/map"),
                 ("How long do relays keep events?", "/stats/retention")]


def reach_use():
    """relay_reach keeps only its last state, so its cite repeats no as_of (api.md#cut); its denominator slot is the
    params of the answer."""
    first, last = S.REACH_DAYS
    return ST.use("relay-reach", f"{first}..{last}", REACH_PARAMS, "relay-reach --days 30 --min-checks 5 --network clearnet",
                  REACH_JSON, as_of=False, sql=reach_sql())


def reach_facts(*facts):
    first, last = S.REACH_DAYS
    return [f"30 days: {W.day(first)} to {W.day(last)}", d("clearnet"), *facts, "the last state"]


def reach_how(rows=()):
    """How to read each column. A sentence about refused time or a CDN edge comes only when a row of the table has
    one."""
    refusing = [r for r in rows if r[4] and S.ROW.get(r[0], {}).get("refuses_since")]
    # the bracket stays with the address it opens: a line never ends on "("
    refused = (" " + ", ".join(f'<span class="nowrap">{"(" if i == 0 else ""}{W.relay(r[0])}</span> since '
                               f"{W.day(S.ROW[r[0]]['refuses_since'])}" for i, r in enumerate(refusing)) + ")"
               if refusing else "")
    edge = (["Edge: a relay behind a CDN answers from the edge of the CDN. Its time is to that edge, not to the relay."]
            if any((S.ROW.get(r[0]) or {}).get("cdn") for r in rows) else [])
    return [
        "Reachable, 30 d: the reachable time over the measured time (reachable plus unreachable), from the census "
        "rounds of the last 30 closed days. One relay, one share: it says what this installation could reach, not that "
        "the relay was down for others.",
        f"Unknown: health <code>unknown</code>, before the first health, a round with status <code>unknown</code>, or no "
        f"census round (on {W.day('2026-11-21')} the census did not run). Refused: the latest round said that the relay "
        f"refused this installation{refused}; it is never unreachable. Unknown and refused time stay out of the share.",
        f"Under {d(MIN_CHECKS)} checks the share reads “not measured”, never 0, and the relay comes last.",
        "Open, median and Read, median take the latency values of the days and compare only inside one network: a Tor "
        "circuit adds seconds that say nothing about the relay. No number joins the share and a latency.",
        *edge,
        "Relay reach keeps only its last state, one row per relay and day. Another installation measures from another "
        "place and sees other numbers.",
    ]


def reach_answer():
    return ST.answer([dict(label="Clearnet relays measured, 30 d", num=n(MEASURED),
                           lines=[f"of {n(CLEARNET)} collected clearnet relays",
                                  f"{n(CLEARNET - MEASURED)} with fewer than {d(MIN_CHECKS)} checks: not measured"])],
                     W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))


def reach_change(network="clearnet"):
    return ST.change_block("/stats/relay-reach", reach_form(network), network_links(network), span=12,
                           note="No <code>as_of</code>: relay reach keeps only its last state.")


def reach_page():
    # the first page of the clearnet items in their order: the best shares. The sample relays below 99 % are further
    # down the list, on later pages (relays-reach.html shows them in the relay list).
    rows = [r for r in reach_order(S.REACH) if measured(r) and availability(r) >= 0.99]
    last = rows[-1]
    cursor = W.cursor([round(availability(last), 4), last[0]], "days=30&min_checks=5&network=clearnet")
    table = W.block("clearnet", f'Clearnet relays <span class="n">{n(CLEARNET)}</span>',
                    W.table(REACH_COLS, reach_rows(rows), size="wide", dense=True)
                    + W.pager(f"1–{len(rows)} of {n(CLEARNET)}{SEP}sorted by the reachable share, then relay; not measured last",
                              f"/stats/relay-reach?network=clearnet&cursor={cursor}"),
                    aside=f"{n(MEASURED)} measured{SEP}{n(CLEARNET - MEASURED)} with fewer than {d(MIN_CHECKS)} checks", span=12,
                    source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))
    return ST.qpage("stats-relay-reach.html", "/stats/relay-reach", REACH_Q, "relays", json=REACH_JSON, cli=REACH_CLI,
                    facts=reach_facts(), answer_=reach_answer(), meaning_=REACH_MEANING, main=[table, reach_change()],
                    how=reach_how(rows), how_more=f'<a href="{REACH_DOCS}">How the table is computed</a>. {ST.HOW_MORE}',
                    use_=reach_use(), related_=REACH_RELATED,
                    description=(f"The reachable share of {MEASURED:,} clearnet relays in 30 days, with their open and read "
                                 f"medians, as {S.IDENTITY_NAME} measured them. Data to {S.REACH_DAYS[1]}."))


LIST_N = 3


def reach_list_page():
    """A relay list in place of the registry: every network-wide word becomes "of the N relays this installation
    collects" (web.md#states). The facts say it once."""
    rows = reach_order(REACH_ROW[u] for u in ("wss://nos.lol", "wss://relay.primal.net", "wss://relay.damus.io"))
    note = W.notice("note", f"This installation collects a list of {n(LIST_N)} relays",
                    "It collects a list of relays (<code>[collect] relays</code>), not the network: no other relay is "
                    "measured here.", ways=["bigbrotr relay list"])
    table = W.block("list", f'Clearnet relays <span class="n">{n(LIST_N)}</span>',
                    W.table(REACH_COLS, reach_rows(rows), size="wide", dense=True), span=12,
                    source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))
    return ST.qpage("stats-relay-reach-list.html", "/stats/relay-reach", REACH_Q, "relays", json=REACH_JSON, cli=REACH_CLI,
                    facts=reach_facts(f"of the {n(LIST_N)} relays this installation collects"), note=note,
                    meaning_=REACH_MEANING, main=[table, reach_change()], how=reach_how(rows), use_=reach_use(),
                    related_=REACH_RELATED, public=False, state="a relay list of 3 relays in place of the registry")


def reach_census_off_page():
    note = W.notice("note", "Reach: not measured by this installation",
                    f"{CENSUS_OFF} There is no health over time and no open or read time to take a median of. The "
                    f"collection data stay on the {a('/relays', 'relay pages')}.",
                    ways=CENSUS_WAYS)
    return ST.qpage("stats-relay-reach-census-off.html", "/stats/relay-reach", REACH_Q, "relays", json=REACH_JSON,
                    cli=REACH_CLI, facts=reach_facts(), complete_words="not measured by this installation", note=note,
                    meaning_=REACH_MEANING, main=[reach_change()], how=reach_how(), related_=REACH_RELATED, public=False,
                    state="the census is off")


# ---------------------------------------------------------------- reach on the relay list
def reach_cell(url):
    """The cell "Reachable, 30 d" of the directory: the share, and under it the hours that it rests on; the hours with
    no result are in the title."""
    x = REACH_ROW.get(url)
    if not x or not measured(x):
        return W.unknown("not measured")
    _, reach, unreach, unk, refused = x[:5]
    tip = f"{hnum(unk)} h unknown" + (f", {hnum(refused)} h refused" if refused else "")
    return f'<span title="{tip}">{W.pct(availability(x))}</span>' + RS.under(f"of {hours(reach + unreach)}")


def relays_reach_page():
    """The directory from v0.10: one column more, "Reachable, 30 d", and the list sorts by it."""
    query = f"view=directory&{RS.BASE_Q}&sort=reachable_share"
    order = lambda r: (-(availability(REACH_ROW[r["url"]]) if r["url"] in REACH_ROW else 0), r["url"])   # noqa: E731
    last = max(S.RELAY_ROWS, key=order)
    body, json = RS.directory_body(reach={r["url"]: reach_cell(r["url"]) for r in S.RELAY_ROWS}, sort="reachable_share",
                                   sort_words="reachable, 30 d", query=query, order=order,
                                   cursor=W.cursor([round(availability(REACH_ROW[last["url"]]), 4), last["url"]], "b07e"),
                                   views=("bb.relay", "bb.relay_check_latest", "bb.relay_reach(days)"))
    return W.Page("relays-reach.html", "/relays", "Relays", RS.head(json, f"{json}&format=csv") + body, place="Relays", json=json,
                  operator=False, public=True, description=RS.DESCRIPTION,
                  cli="bigbrotr relay list --network clearnet,tor --sort reachable_share",
                  state="v0.10: the directory with the column Reachable, 30 d, sorted by it")


# ---------------------------------------------------------------- reach on the relay page
def reach_block(url=S.RELAY):
    url_, reach, unreach, unk, refused, checks, open_ms, read_ms, values = REACH_ROW[url]
    measured_h = reach + unreach
    # the vocabulary of every meter (base.css, the coverage meter of the home page): solid for what was seen, an
    # outline for "looked, nothing there" (unreachable), the hatch for the hours with no result (unknown, refused);
    # the key is in words, and names the refused hours apart
    parts = [(reach, "ok", "reachable"), (unreach, "none", "unreachable"), (unk, "unknown", "unknown"),
             (refused, "unknown", "refused")]
    label = ", ".join(f"{w} {hnum(v)} h" for v, _, w in parts)
    meter = W.meter([(v, c, f"{w} {hnum(v)} h") for v, c, w in parts], f"The 720 hours of the 30 days: {label}", "reach")
    body = (meter
            + W.say(f"Solid: {hours(reach)} reachable. Outline: {hours(unreach)} unreachable. Hatched, no result: "
                    f"{hours(unk)} unknown{SEP}{hours(refused)} refused. The parts add up to the 720 hours of the 30 days. "
                    f"Open {latency(open_ms)} and read {latency(read_ms)} are the medians of {n(values)} latency values of "
                    f"the same days; they compare only with other clearnet relays. {n(checks)} census checks; on "
                    f"{W.day('2026-11-21')} the census did not run."))
    return W.block("reach", "Reachable, 30 days", body,
                   aside=f"{W.day(S.REACH_DAYS[0])} to {W.day(S.REACH_DAYS[1])}",
                   source=W.src(["bb.relay_reach(days)"], json=f"/v1/stats/relay-reach?relay={url}",
                                sql=f"SELECT reachable_s, unreachable_s, unknown_s, refused_s, reachable_share, checks,\n"
                                    f"       open_p50_ms, read_p50_ms, latency_values\nFROM bb.relay_reach(days = 30)\n"
                                    f"WHERE relay_url = '{url}';"))


def relay_reach_page():
    """The relay page from v0.10: the answer line and the first figure are the reachable share, the fact sheet has the
    place among the relays of the network, and the Summary shows the 720 hours of the window."""
    body = (RL.header(S.RELAY, RL.damus_facts(), RL.JSON, [RL.LIMITED], answer=RL.damus_answer(reach=True))
            + RL.figures(reach=True) + RL.tabs("summary") + RL.summary_blocks(reach=True, extra=reach_block()))
    return W.Page("relay-reach.html", RL.BASE, "Relay relay.damus.io", body, place="Relays", json=RL.JSON, operator=False, public=True,
                  cli="bigbrotr relay show wss://relay.damus.io", state="v0.10: the relay page with Reachable, 30 d",
                  share_title=f"relay.damus.io · relay · {S.IDENTITY_NAME}", description=RL.DESCRIPTION_REACH)


# ---------------------------------------------------------------- zaps
ZAPS_JSON = "/v1/stats/zaps?month=2026-11&target_type=p"
ZAPS_CLI = "bigbrotr stats zaps --month 2026-11 --target-type p"
TOP10 = 0.87


def hexkey(seed):
    return hashlib.sha256(seed.encode()).hexdigest()


# receivers of 2026-11 (target_type p): name or None, receipts, sats, median sats, invalid, repeated, implausible,
# self (count, sats), receiver_signed (count, sats). Sum and median count only the class `counts`.
ZAPS = [
    ("mara", 18_204, 9_402_331, 100, 41, 12, 2, (3, 2_100), (0, 0)),
    (None, 11_920, 6_118_402, 210, 18, 4, 0, (0, 0), (412, 880_118)),
    (None, 9_331, 31_204_880, 21, 902, 77, 9, (61, 14_022), (0, 0)),
    ("dvm-translate", 7_402, 1_204_119, 50, 3, 0, 0, (0, 0), (6_118, 902_330)),
    (None, 5_118, 2_331_904, 69, 12, 1, 1, (1_204, 120_400), (0, 0)),
    (None, 4_090, 812_330, 21, 0, 0, 0, (0, 0), (0, 0)),
]


def sats(v):
    return q(f"{v:,}", "sats")


def apart(pair):
    """A class counted apart: its count and its sum. A counted zero is 0, never a dash (a dash: cannot exist)."""
    c, s = pair
    return n(0) if not c else f'{n(c)} <span class="muted">·</span> {sats(s)}'


ZAP_MEANING = ("The amounts that kind 9735 zap receipts state, per month and per receiver, zapped event and stated "
               "sender. A receipt counts once per invoice, with a valid amount and a zap request that matches it.")


def zap_key(i):
    return hexkey(f"zap-receiver-{i}")


def zap_rows():
    rows = []
    for i, (name, rec, total, med, inv, rep, impl, self_, recv) in enumerate(ZAPS):
        h = zap_key(i)
        who = a(f"/authors/{h}", (f'<span class="d">{W.esc(name)}</span> ' if name else "") + W.short(h))
        rows.append([who, n(rec), sats(total), sats(med), apart(self_), apart(recv), n(impl), n(inv), n(rep)])
    return rows


# Read as a list, a row has fixed lines: the sum and its median; self; receiver-signed; implausible, invalid and
# repeated (a br cell takes its own line: a class with its sats does not share a line at 390 px)
ZAP_COLS = [C("Receiver", "key"), C("Receipts", "num", r=True), C("Sum", "num", k="sum"),
            C("Median <code>msat_median</code>", "num", k="median"), C("Self", "num", k="self", br=True),
            C("Receiver-signed", "num", k="receiver-signed", br=True),
            C("Implausible", "num", k="implausible"), C("Invalid", "num", k="invalid"),
            C("Repeated", "num", k="repeated")]
ZAPS_SQL = ("SELECT target, receipts, msat, msat_median, self_n, self_msat, recv_n, recv_msat,\n"
            "       implausible, invalid, repeated\nFROM bb.zap_month\n"
            "WHERE month = '2026-11-01' AND target_type = 'p'\nORDER BY receipts DESC, target\nLIMIT 50;")


ZAPS_Q = "Receipt amounts (unverified)"
ZAPS_HOW = [
    "A receipt counts once per invoice, in the month of its <code>created_at</code>, with a valid amount and a zap "
    "request that matches it. The sum and the median count only the receipts that pass every check and fall in no "
    "class below; only the sum has a median.",
    "Self: the stated sender is the receiver. Receiver-signed: the receiver signed the claim of its own income. Both "
    "are counts with their sum, shown apart, never in the sum and never with a median.",
    f"Implausible: an invoice above {q('1,000,000', 'sats')}, in no sum. Invalid: no valid amount, or a zap request "
    "that does not match the receipt. Repeated: an invoice counted before.",
    "Amounts are in sats on the page; the document gives msat. A receipt is a claim of its publisher: BigBrotr does "
    "not ask the receiver's LNURL server and does not check the signature of the zap request inside it.",
    f"Needs kind {d(9735)} at <code>lean</code> or <code>full</code>: the amount and the zap request are in its tags.",
    "Another installation collects from other relays and sees other receipts.",
]
ZAPS_RELATED = [("The ranking", "/rank"), ("How many events were seen?", "/stats/events"), ("Which kinds are in use?", "/kinds")]
ZAPS_FACTS = [f"kind {d(9735)}", d(S.MONTH), '<code>"verified": false</code>']
ZAPS_CLAIM = ('<p class="say claim">A receipt is a claim of its publisher: BigBrotr does not ask the receiver\'s LNURL server '
              "and does not check the signature of the zap request inside it.</p>")


def zaps_form():
    # zap_month keeps the insert day in its key, so as_of is exact (api.md#cut); the target is a row of links over the form
    return [W.field("month", "Created in", value=S.MONTH),
            W.field("since", "Created from", placeholder="YYYY-MM"),
            W.field("until", "Created to", placeholder="YYYY-MM"),
            ST.as_of_field(),
            '<input type="hidden" name="target_type" value="p">']


def zaps_targets():
    return W.filters([("target", [("receivers <code>p</code>", "/stats/zaps?month=2026-11&target_type=p", True, None),
                                  ("zapped events <code>e</code>", "/stats/zaps?month=2026-11&target_type=e", False, None),
                                  ("stated senders <code>P</code>", "/stats/zaps?month=2026-11&target_type=P", False, None)])],
                     label="Targets").replace('<dl class="filters"', '<dl class="filters periods"')


def zaps_page():
    last = len(ZAPS) - 1
    cursor = W.cursor([ZAPS[last][1], zap_key(last)], "month=2026-11&target_type=p")
    head = (ZAPS_CLAIM + W.lede(f"<b>{W.pct(TOP10)} of these receipts were signed by {n(10)} servers.</b> The sums say more "
                                "about those servers than about the network."))
    tiles = ST.answer([dict(label=f"Receivers with a receipt, {d(S.MONTH)}", num=n(84_118),
                            lines=["keys that a receipt names as its receiver", "each with its sum and its median"])],
                      W.src(["bb.zap_month", "bb.zap_signer_month"], json=ZAPS_JSON, sql=ZAPS_SQL))
    table = W.block("receivers", f"Receivers, {d(S.MONTH)}",
                    W.table(ZAP_COLS, zap_rows(), size="wide", dense=True)
                    + W.pager(f"1–{len(ZAPS)} of {n(84_118)} receivers{SEP}sorted by receipts, then key",
                              f"/stats/zaps?month=2026-11&target_type=p&cursor={cursor}"),
                    aside="by <code>created_at</code> month of the receipt", span=12,
                    source=W.src(["bb.zap_month", "bb.zap_signer_month"], json=ZAPS_JSON, sql=ZAPS_SQL))
    form = ST.change_block("/stats/zaps", zaps_form(), zaps_targets(), span=12)
    return ST.qpage("stats-zaps.html", "/stats/zaps", ZAPS_Q, "money", json=ZAPS_JSON, cli=ZAPS_CLI, facts=ZAPS_FACTS,
                    note=head, answer_=tiles, meaning_=ZAP_MEANING, main=[table, form], how=ZAPS_HOW,
                    use_=ST.use("zaps", "2026-11, target_type p", "params none", "zaps --month 2026-11 --target-type p", ZAPS_JSON,
                                link=f"/stats/zaps?month=2026-11&target_type=p&as_of={S.COMPLETE_TO}", sql=ZAPS_SQL),
                    related_=ZAPS_RELATED,
                    description=(f"The amounts that zap receipts state, {S.MONTH}, per receiver. A receipt is a claim of its "
                                 f"publisher, not a payment. Data to {S.COMPLETE_TO}."))


def zaps_skip_page():
    note = (ZAPS_CLAIM
            + W.notice("note", f"Kind {d(9735)} is not collected by this installation (level <code>skip</code>)",
                       "Zap receipts are not stored, so there is no amount to count. Receipt amounts need kind "
                       f"{d(9735)} at <code>lean</code> or <code>full</code>: the amount and the zap request are in its "
                       "tags.",
                       "A raised level applies to new events and imports. Edit the file, check it, restart collect.",
                       ways=['[collect.kinds] "9735" = "lean"', "bigbrotr config check", AN.RESTART]))
    return ST.qpage("stats-zaps-skip.html", "/stats/zaps", ZAPS_Q, "money", json=ZAPS_JSON, cli=ZAPS_CLI, facts=ZAPS_FACTS,
                    complete_words="not collected", note=note, meaning_=ZAP_MEANING,
                    main=[ST.change_block("/stats/zaps", zaps_form(), zaps_targets(), span=12)], how=ZAPS_HOW,
                    related_=ZAPS_RELATED, public=False, state="kind 9735 not collected (level skip)")


# ---------------------------------------------------------------- the author's rank and follows
# The run, the scale, the figures of one key and the states come from routes/rank.py: one run 412 on every page.
from routes import rank as RK  # noqa: E402

COUNTS = {"followers": 1873, "muted_by": 12, "reports_recd": 3, "reports_sent": 0, "posts": 1102, "replies": 101,
          "reactions_recd": 4210, "first_created_at": 1672531201}
AUTHOR_SCORE, AUTHOR_POSITION = 3.1e-6, 20_518         # rank 25 by the scale of the run (statistics.md#rank)
RANK_SQL = (f"SELECT position, rank, score, followers\nFROM bb.rank\nWHERE run = {RK.RUN['run']} "
            f"AND pubkey = unhex('{S.PUBKEY}');\n\n" + RK.SQL_RUN)
# the measured counts (api.md#res-author): they exist with no rank too; with no run, followers come from the follows
COUNTS_SQL = (f"SELECT posts, replies, reactions_recd, reports_recd, reports_sent, first_ca, as_of\nFROM bb.author_counts\n"
              f"WHERE pubkey = unhex('{S.PUBKEY}');\n\nSELECT count() AS muted_by\nFROM bb.mutes\n"
              f"WHERE dst = unhex('{S.PUBKEY}');")
FOLLOWERS_SQL = (f"SELECT count() AS followers\nFROM bb.follow_span\nWHERE target = unhex('{S.PUBKEY}')\n"
                 "  AND t_to = 18446744073709551615;")


def counts_part(cut):
    """The measured counts in the order of web.md#author: followers, muted by, reports, posts, replies, reactions
    received, first created_at, the cut."""
    c = COUNTS
    return (W.figs([("Followers", n(c["followers"]), "in-edges of the run's graph" if cut == "run" else f"current kind {d(3)} lists"),
                    ("Muted by", n(c["muted_by"]), f"current public kind {d(10000)} lists"),
                    ("Reports received", n(c["reports_recd"]), f"{n(c['reports_sent'])} sent{SEP}kind {d(1984)}"),
                    ("Posts", n(c["posts"]), f"kind {d(1)} with no <code>e</code> tag")], "Measured counts")
            + W.facts([("replies", n(c["replies"]), f"kind {d(1)} with an <code>e</code> tag"),
                       ("reactions received", n(c["reactions_recd"]), f"kind {d(7)} of other authors"),
                       ("first created_at", AU.when(c["first_created_at"])),
                       ("cut", f"insert day {W.day(RK.RUN['as_of'])}",
                        f"the cut of run {d(RK.RUN['run'])}" if cut == "run" else "the last closed day")]))


def rank_part():
    return (f'<h3 class="sub-h">Rank of run {d(RK.RUN["run"])}</h3>'
            + RK.key_figs(AUTHOR_SCORE, AUTHOR_POSITION, "Rank of the newest converged run")
            + RK.run_line()
            + W.say("<b>An opinion from the point of view of these seeds.</b> The rank says how close this key is to the "
                    "seeds in the follow lists that this installation stored; the counts above are measured. "
                    f"See {a('/rank', 'the ranking of run ' + d(RK.RUN['run']))}."))


def rank_absent(rank_state):
    """No rank on a page that answers 200: one unknown line in the words of web.md#author, what the document says
    (api.md#res-author), and a link to /rank, which keeps the full notice with its ways forward."""
    return ('<h3 class="sub-h">Rank</h3>'
            + W.say(f"{W.unknown(RK.ABSENT[rank_state])}. The reason and the ways forward are on "
                    f"{a('/rank', 'the ranking page')}.")
            + W.cap(f"<code>rank</code> <code>null</code>{SEP}<code>rank_state</code> "
                    f"<code>\"{rank_state}\"</code>{SEP}the counts stay"))


def rank_block(rank_html, cut="run"):
    # a page with no rank cites only the views that hold its counts
    views, sql = ((["bb.author_counts", "bb.mutes", "bb.rank", "bb.rank_runs"], COUNTS_SQL + "\n\n" + RANK_SQL)
                  if cut == "run" else
                  (["bb.author_counts", "bb.mutes", "bb.follow_span"], COUNTS_SQL + "\n\n" + FOLLOWERS_SQL))
    return W.block("rank", "Rank and counts", counts_part(cut) + rank_html,
                   aside="measured counts first; the rank is an opinion of the seeds", span=12,
                   source=W.src(views, json=AU.JSON, sql=sql))


def follows_block():
    return W.block("follows", "Follows gained and lost",
                   W.figs([("Followers gained", n(41), f"since {W.day('2026-11-09')}"),
                           ("Followers lost", n(9), "in the same 30 days")], "Followers in 30 days")
                   + W.say("Only the follow lists this installation stored: a list version that no collected relay served "
                           "is not seen, so a change in it is not counted."),
                   aside=f"last 30 days{SEP}to {W.day(S.COMPLETE_TO)}", span=12,
                   source=W.src(["bb.follow_span"], json=AU.JSON,
                                sql=f"-- follows gained and lost: the spans of follow_span that start or end in the window\n"
                                    f"SELECT countIf(t_from >= toUnixTimestamp('2026-11-09')) AS gained,\n"
                                    f"       countIf(t_to >= toUnixTimestamp('2026-11-09')\n"
                                    f"               AND t_to < toUnixTimestamp('2026-12-09')) AS lost\nFROM bb.follow_span\n"
                                    f"WHERE target = unhex('{S.PUBKEY}');"))


def author_with(rank_html, cut, file, state):
    body = (W.title("Author", f'<span class="d">{W.esc(S.NAME)}</span>', json=AU.JSON,
                    sub=[f'<span class="d" title="{S.NPUB}">{S.NPUB[:17]}…{S.NPUB[-7:]}</span>',
                         f"pubkey {W.short(S.PUBKEY)}", f"{n(AU.TOTAL)} events stored"])
            + "\n" + W.grid(AU.header(), AU.numbers())
            + "\n" + W.grid(rank_block(rank_html, cut))
            + "\n" + W.grid(follows_block())
            + "\n" + W.grid(AU.kinds_block())
            + "\n" + W.grid(AU.outbox_block())
            + "\n" + W.grid(AU.activity_block())
            + "\n" + W.grid(AU.latest_block()))
    return W.Page(file, AU.PATH, f"Author {S.NAME}", body, json=AU.JSON, cli=f"bigbrotr author {S.NPUB}", state=state)


def author_rank_page():
    return author_with(rank_part(), "run", "author-rank.html", "v0.10: seeds set, the newest run converged")


def author_no_seeds_page():
    return author_with(
        rank_absent("no seeds"), "day", "author-rank-no-seeds.html", "no seeds: the counts stay, no rank")


def author_over_bound_page():
    return author_with(
        rank_absent("over the memory bound"), "day", "author-rank-over-bound.html",
        "the follow graph over the memory bound: the counts stay, no rank")


# ---------------------------------------------------------------- the questions at v0.10 on /stats
def v010_rows():
    """The rows that v0.10 adds to the index of /stats, after those of v0.8."""
    top = reach_order(S.REACH)[0]
    return [("relays", "/stats/relay-reach", "How reachable are the relays?",
             f"30 days, clearnet: {n(MEASURED)} relays measured; {AN.host(top[0])} reachable {share(top)}", None, "", None),
            ("money", "/stats/zaps", "Receipt amounts (unverified)",
             f"{d(S.MONTH)}: {W.pct(TOP10)} of the receipts signed by {n(10)} servers", None, "", None),
            ("money", "/rank", "The ranking", "the newest converged run of the personalized PageRank, from the seeds of this installation",
             None, "", None)]


def index_page():
    """/stats at v0.10: the catalogue with the questions of v0.8 and v0.10 in their themes (nine themes)."""
    return W.Page("stats-v010.html", "/stats", "Statistics", ST.index_body(ST.catalogue() + AN.v08_rows() + v010_rows()),
                  place="Statistics", json="/v1/stats", cli="bigbrotr stats",
                  state="the index at v0.10: reach, receipt amounts and the ranking added; nine themes")


def pages():
    return [index_page(), reach_page(), reach_list_page(), reach_census_off_page(), relays_reach_page(), relay_reach_page(),
            zaps_page(), zaps_skip_page(), author_rank_page(), author_no_seeds_page(), author_over_bound_page()]
