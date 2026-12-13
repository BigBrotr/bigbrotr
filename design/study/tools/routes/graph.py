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
REACH_MEANING = ("Two numbers per relay, each from this installation, never combined into one score: availability, the "
                 "reachable time over the judged time, and latency, the median of the census <code>open</code> and "
                 "<code>read</code> times of the window, compared only between relays of one network.")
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
    """The availability share with its judged and unknown hours in the title (web.md#relay-list: "97.1 % of 696 h
    judged, 24 h unknown"); under 5 checks "not measured"."""
    url, reach, unreach, unk, refused, checks = r[:6]
    if not measured(r):
        return f'<span title="{checks} checks in 30 days, fewer than min_checks {MIN_CHECKS}">{W.unknown("not measured")}</span>'
    tip = (f"{availability(r) * 100:.1f} % of {hnum(reach + unreach)} h judged, {hnum(unk)} h unknown"
           + (f", {hnum(refused)} h refused" if refused else ""))
    return f'<span title="{tip}">{W.pct(availability(r))}</span>'


def latency(ms):
    return q(f"{ms / 1000:.1f}", "s") if ms >= 1000 else q(ms, "ms")


# The words of the reach pages: "Availability" and "Open, median" / "Read, median", as in the Reach block of the relay
# page; the window (30 days) is in the title of the page and of the block. Read as a list, a row has fixed lines: the
# hours, the checks, the two medians, the latency values (a br cell takes its own line).
REACH_COLS = [C("Relay", "key"), C("Availability", "num", r=True), C("Judged", "num", k="judged"),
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
        # "edge" stands before the number, as in the RTT column of the relay list: the numbers stay aligned
        edge = f'<span class="muted words" title="the time to the edge of {W.esc(cdn)}, not to the relay">edge</span> ' if cdn else ""
        opened = f'<span class="nowrap">{edge}{latency(open_ms)}</span>' if cdn else latency(open_ms)
        out.append([RS.relay_cell(url), share(r), hours(reach + unreach, dec[0]), hours(unk, dec[1]),
                    hours(refused, dec[2]), n(checks),
                    opened, latency(read_ms), n(values)])
    return out


def reach_form(network="clearnet"):
    """The read parameters; the network is the filter row under the form, so the form only carries it."""
    return ST.qform("/stats/relay-reach", [
        W.field("days", "Last closed", value="30"),
        W.field("min_checks", "Fewest checks", value=str(MIN_CHECKS), hint="fewer: “not measured”"),
        f'<input type="hidden" name="network" value="{network}">'],
        note="No <code>as_of</code>: relay reach keeps only its last state, one row per relay and day. "
             f'<a href="{REACH_DOCS}">How it is computed</a>.')


def network_filter(current="clearnet"):
    return W.filters([("network", [(nw, f"/stats/relay-reach?network={nw}", nw == current, k) for nw, k, _, _ in S.NETWORKS])])


def reach_sql(network="clearnet"):
    return ("SELECT x.relay_url, x.reachable_s, x.unreachable_s, x.unknown_s, x.refused_s, x.availability,\n"
            "       x.checks, x.open_ms_p50, x.read_ms_p50, x.latency_values\n"
            "FROM bb.relay_reach(days = 30) AS x\nJOIN bb.relay AS r ON r.url = x.relay_url\n"
            f"WHERE r.network = '{network}'\nORDER BY x.availability DESC NULLS LAST, x.relay_url;")


REACH_PARAMS = "days 30 · min_checks 5 · network clearnet"     # params of the answer, every read parameter (api.md#cut)


def reach_cite():
    """relay_reach keeps only its last state, so its cite repeats no as_of (api.md#cut); its denominator slot is the
    params of the answer."""
    first, last = S.REACH_DAYS
    return ST.cite("relay-reach", f"{first}..{last}", REACH_PARAMS,
                   "relay-reach --days 30 --min-checks 5 --network clearnet", as_of=False)


def reach_head(*facts):
    """The title, the facts of the window and the meaning of the document: the answer comes right under them."""
    first, last = S.REACH_DAYS
    return (ST.head("Relay reach, 30 days", REACH_JSON, f"days {W.day(first)} to {W.day(last)}", "from this installation",
                    *facts)
            + AN.meaning(REACH_MEANING))


def reach_cap(rows):
    """The words under the table: how to read each column. A sentence about refused time or a CDN edge comes only
    when a row of the table has one."""
    refusing = [r for r in rows if r[4] and S.ROW.get(r[0], {}).get("refuses_since")]
    # the bracket stays with the address it opens: a line never ends on "("
    refused = (" " + ", ".join(f'<span class="nowrap">{"(" if i == 0 else ""}{W.relay(r[0])}</span> since '
                               f"{W.day(S.ROW[r[0]]['refuses_since'])}" for i, r in enumerate(refusing)) + ")"
               if refusing else "")
    edge = (" Edge: a relay behind a CDN answers from the edge of the CDN."
            if any((S.ROW.get(r[0]) or {}).get("cdn") for r in rows) else "")
    return W.cap(f"Availability: reachable time over judged time (reachable plus unreachable). Unknown: health "
                 f"<code>unknown</code>, before the first health, a round with status <code>unknown</code>, or no census "
                 f"round (on {W.day('2026-11-21')} the census did not run). Refused: the latest round said the relay "
                 f"refused this installation{refused}; never unreachable. Unknown and refused time stay out of the share. "
                 f"Under {d(MIN_CHECKS)} checks the share reads “not measured”, never 0, and the relay comes last. The "
                 f"open and read medians take the latency values of the window and compare only inside one network: a "
                 f"Tor circuit adds seconds that say nothing about the relay.{edge}")


def reach_page():
    # the first page of the clearnet items in their order: the best shares. The sample relays below 99 % are further
    # down the list, on later pages (relays-reach.html shows them in the relay list).
    rows = [r for r in reach_order(S.REACH) if measured(r) and availability(r) >= 0.99]
    last = rows[-1]
    cursor = W.cursor([round(availability(last), 4), last[0]], "days=30&min_checks=5&network=clearnet")
    body = (reach_head()
            + reach_form() + network_filter()
            + W.block("clearnet", f'Clearnet relays <span class="n">{n(CLEARNET)}</span>',
                      W.table(REACH_COLS, reach_rows(rows), size="wide", dense=True)
                      + W.pager(f"1–{len(rows)} of {n(CLEARNET)}{SEP}sorted by availability, then relay; not measured last",
                                f"/stats/relay-reach?network=clearnet&cursor={cursor}")
                      + reach_cap(rows),
                      aside=f"{n(MEASURED)} measured{SEP}{n(CLEARNET - MEASURED)} with fewer than {d(MIN_CHECKS)} checks",
                      source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))
            + reach_cite())
    return W.Page("stats-relay-reach.html", "/stats/relay-reach", "Relay reach", body, place="Statistics", json=REACH_JSON,
                  cli=REACH_CLI, state="a token holder, v0.10: the clearnet table")


LIST_N = 3


def reach_list_page():
    """A relay list in place of the registry: every network-wide word becomes "of the N relays this installation
    collects" (web.md#states). The title says it once."""
    rows = reach_order(REACH_ROW[u] for u in ("wss://nos.lol", "wss://relay.primal.net", "wss://relay.damus.io"))
    body = (reach_head(f"of the {n(LIST_N)} relays this installation collects")
            + reach_form()
            + W.block("list", f'Clearnet relays <span class="n">{n(LIST_N)}</span>',
                      W.table(REACH_COLS, reach_rows(rows), size="wide", dense=True)
                      + W.say("This installation collects a list of relays (<code>[collect] relays</code>), not the "
                              "network: no other relay is measured here.")
                      + reach_cap(rows),
                      source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))
            + reach_cite())
    return W.Page("stats-relay-reach-list.html", "/stats/relay-reach", "Relay reach", body, place="Statistics",
                  json=REACH_JSON, cli=REACH_CLI, state="a relay list of 3 relays in place of the registry")


def reach_census_off_page():
    body = (reach_head()
            + W.notice("note", "Reach: not measured by this installation",
                       f"{CENSUS_OFF} There is no health over time and no open or read time to take a median of. The "
                       f"collection data stay on the {a('/relays', 'relay pages')}.",
                       ways=CENSUS_WAYS)
            + W.block("relays", "Relays",
                      W.say(W.unknown("not measured by this installation") + ": the census is off, so the view has no row."),
                      source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql())))
    return W.Page("stats-relay-reach-census-off.html", "/stats/relay-reach", "Relay reach", body, place="Statistics",
                  json=REACH_JSON, cli=REACH_CLI, state="the census is off")


# ---------------------------------------------------------------- reach on the relay list
# one column more than the relay list in the same 1,112 px of block: the software and the NIPs take two lines (a <br>
# that the list form drops; the dot between them shows only there); "edge 31 ms" stays on one line, as in the relay list
# the column sorts by availability (web.md:200): its head is the sort link, as "Unexplained" is
REACH_LIST_COLS = (RS.COLS[:2] + [C(a(RS.SORT_UNEXPLAINED.replace("unexplained_share", "availability"), "Reach<br>30 d"),
                                    "num", k="reach 30 d")] + RS.COLS[2:-1]
                   + [C("Software,<br>NIPs declared (tested)", "words", k="software")])


def rtt_reach(r, x):
    """The RTT cell of the relay list with the open median of 30 d. One title holds every fact of the cell: a title
    inside another hides the outer one."""
    facts = (["no ok open check in 24 h"] if r["rtt"] is None else []) + (
        [f"the time to the edge of {r['cdn']}, not to the relay"] if r["cdn"] else []) + (
        [f"open, median 30 d: {x[6]:,} ms of {x[8]:,} latency values"] if x and measured(x) else [])
    plain = re.sub(r' title="[^"]*"', "", RS.rtt_cell(r))
    if r["cdn"]:
        plain = f'<span class="nowrap">{plain}</span>'
    return f'<span title="{W.esc("; ".join(facts))}">{plain}</span>' if facts else plain


def reach_list_table():
    rows = []
    for r in sorted(S.RELAY_ROWS, key=lambda r: (-r["events_30d"], r["url"])):     # sort=events_30d, then URL
        x = REACH_ROW.get(r["url"])
        rows.append([W.relay_short(r["url"]), RS.health_cell(r), share(x) if x else W.unknown("not measured"),
                     rtt_reach(r, x), W.big(r["events_30d"]), RS.soh_cell(r), RS.removals_cell(r), RS.history_cell(r),
                     RS.check_cell(r), f'{d(W.esc(r["software"]))}<span class="lsep">&nbsp;·</span> <br>{RS.nips(r)}'])
    return W.table(REACH_LIST_COLS, rows, form="list", size="xxl", dense=True, extra_cls="relays")


def relays_reach_page():
    query = RS.QUERY
    src = W.src(["bb.relay", "bb.relay_check_latest", "bb.relay_reach(days)"], json=f"/v1/relays?{query}",
                sql="SELECT r.url, r.state, r.health, l.ms AS open_ms, x.availability, x.open_ms_p50\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "LEFT JOIN bb.relay_reach(days = 30) AS x ON x.relay_url = r.canonical_url\n"
                    "WHERE r.state = 'active' AND r.network IN ('clearnet', 'tor') AND r.url = r.canonical_url\n"
                    "ORDER BY r.url;")
    body = (RS.head("collected")
            + RS.filter_rows("collected", current={"state": ["active"], "network": ["clearnet", "tor"],
                                                   "sort": ["events_30d"]})
            + RS.counts_line()
            + W.block("list", f'Collected relays <span class="n">{n(RS.MATCH)}</span>',
                      RS.match_line(RS.MATCH, f"/v1/relays?{query}&format=csv") + reach_list_table()
                      + W.pager(f"1–{len(S.RELAY_ROWS)} of {n(RS.MATCH)}{SEP}sorted by seen 30 d, then URL",
                                f"/relays?{query}&cursor={RS.LAST_CURSOR}")
                      + RS.heads_note()
                      + W.cap(f"Reach 30 d: the availability of {a('/stats/relay-reach', 'relay reach')}, from this "
                              "installation; its title gives the judged and unknown hours. The title of the RTT cell gives "
                              "the open median of the same 30 days. The column sorts by availability; latency sorts only "
                              "inside one network filter. No column combines the two. A long host is cut in the middle; "
                              "its title and its link hold the full address."),
                      aside="each word from this installation", source=src))
    return W.Page("relays-reach.html", "/relays", "Relays", body, place="Relays", json=f"/v1/relays?{query}",
                  cli="bigbrotr relay list --state active --network clearnet,tor --sort events_30d",
                  state="v0.10: the relay list with reach 30 d")


# ---------------------------------------------------------------- reach on the relay page
def reach_block(url=S.RELAY):
    url_, reach, unreach, unk, refused, checks, open_ms, read_ms, values = REACH_ROW[url]
    judged = reach + unreach
    # the vocabulary of every meter (base.css, the coverage meter of the home page): solid for what was seen, an
    # outline for "looked, nothing there" (unreachable), the hatch for what was not judged (unknown, refused); the key
    # is in words, and names the refused hours apart
    parts = [(reach, "ok", "reachable"), (unreach, "none", "unreachable"), (unk, "unknown", "unknown"),
             (refused, "unknown", "refused")]
    meter = "".join(f'<i class="{c}" style="flex:{v} 1 0" title="{w} {hnum(v)} h"></i>' for v, c, w in parts if v)
    label = ", ".join(f"{w} {hnum(v)} h" for v, _, w in parts)
    body = (W.figs([("Availability", W.pct(reach / judged), f"of {hours(judged)} judged{SEP}{hours(unk)} unknown"),
                    ("Open, median", latency(open_ms), f"of {n(values)} latency values"),
                    ("Read, median", latency(read_ms), f"of {n(values)} latency values")], "Reach in short")
            + f'<div class="meter reach" role="img" aria-label="The 720 hours of the window: {label}">{meter}</div>'
            + W.say(f"Solid: {hours(reach)} reachable. Outline: {hours(unreach)} unreachable. Hatched, not judged: "
                    f"{hours(unk)} unknown{SEP}{hours(refused)} refused. The parts add up to the 720 hours of the window. "
                    f"Two numbers from this installation, never one score. The open and read medians compare only with "
                    f"other clearnet relays. {n(checks)} census checks in the window; on {W.day('2026-11-21')} the census "
                    "did not run."))
    return W.block("reach", "Reach, 30 days", body,
                   aside=f"clearnet{SEP}{W.day(S.REACH_DAYS[0])} to {W.day(S.REACH_DAYS[1])}", span=6,
                   source=W.src(["bb.relay_reach(days)"], json=f"/v1/stats/relay-reach?relay={url}",
                                sql=f"SELECT reachable_s, unreachable_s, unknown_s, refused_s, availability, checks,\n"
                                    f"       open_ms_p50, read_ms_p50, latency_values\nFROM bb.relay_reach(days = 30)\n"
                                    f"WHERE relay_url = '{url}';"))


def relay_reach_page():
    body = (RL.header(S.RELAY, RL.damus_facts(), RL.JSON, [RL.LIMITED, "No alert about this relay."])
            + RL.tabs("summary")
            + RL.numbers()
            # the blocks of v0.8 stay (web.md#relay); the half-width blocks come in pairs, so no row has a hole
            + W.grid(RL.health_block(), reach_block(), RL.nip11_block(span=6), RL.latest_checks(), RL.seen_block(),
                     RL.soh_block(), RL.removals_block(), AN.relay_idc_block(), AN.relay_dc_block(), AN.relay_sa_block(),
                     RL.history_block(), RL.delay_block(), RL.sessions_block()))
    return W.Page("relay-reach.html", RL.BASE, "Relay relay.damus.io", body, place="Relays", json=RL.JSON,
                  cli="bigbrotr relay show wss://relay.damus.io", state="v0.10: the relay page with Reach, 30 days")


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
            "WHERE month = 202611 AND target_type = 'p'\nORDER BY receipts DESC, target\nLIMIT 50;")


def zaps_head():
    """The title and its facts, what it counts, then the claim: the order of every statistics page."""
    return (ST.head("Receipt amounts (unverified)", ZAPS_JSON, f"created {d(S.MONTH)}")
            + AN.meaning(ZAP_MEANING)
            + W.say("A receipt is a claim of its publisher: BigBrotr does not ask the receiver's LNURL server and does not "
                    "check the signature of the zap request inside it.", ).replace('class="say"', 'class="say claim"', 1))


def zaps_page():
    # zap_month keeps ins in its key, so as_of is exact (api.md#cut); the target is the filter row under the form
    form = ST.qform("/stats/zaps", [
        W.field("month", "Created in", value=S.MONTH),
        W.field("since", "Created from", placeholder="YYYY-MM"),
        W.field("until", "Created to", placeholder="YYYY-MM"),
        ST.as_of_field(),
        '<input type="hidden" name="target_type" value="p">'])
    tt = W.filters([("target", [("receivers <code>p</code>", "/stats/zaps?month=2026-11&target_type=p", True, None),
                                ("zapped events <code>e</code>", "/stats/zaps?month=2026-11&target_type=e", False, None),
                                ("stated senders <code>P</code>", "/stats/zaps?month=2026-11&target_type=P", False, None)])])
    last = len(ZAPS) - 1
    cursor = W.cursor([ZAPS[last][1], zap_key(last)], "month=2026-11&target_type=p")
    body = (zaps_head()
            + W.lede(f"<b>{W.pct(TOP10)} of these receipts were signed by {n(10)} servers.</b> The sums say more about "
                     "those servers than about the network.")
            + form + tt
            + W.block("receivers", f"Receivers, {d(S.MONTH)}",
                      W.table(ZAP_COLS, zap_rows(), size="wide", dense=True)
                      + W.pager(f"1–{len(ZAPS)} of {n(84_118)} receivers{SEP}sorted by receipts, then key",
                                f"/stats/zaps?month=2026-11&target_type=p&cursor={cursor}")
                      + W.cap(f"Sum and median count only the receipts that pass every check and fall in no class below; "
                              f"only the sum has a median. Self and receiver-signed are counts with their sum, never a "
                              f"median. Self: the stated sender is the receiver. Receiver-signed: "
                              f"the receiver signed the claim of its own income. Implausible: an invoice above "
                              f"{q('1,000,000', 'sats')}, in no sum. Invalid: no valid amount, or a zap request that does not "
                              "match the receipt. Repeated: an invoice counted before. Amounts in sats; the document gives "
                              "msat."),
                      aside=f'<code>"verified": false</code>{SEP}by <code>created_at</code> month of the receipt',
                      source=W.src(["bb.zap_month", "bb.zap_signer_month"], json=ZAPS_JSON, sql=ZAPS_SQL))
            + ST.cite("zaps", "2026-11, target_type p", "params none", "zaps --month 2026-11 --target-type p"))
    return W.Page("stats-zaps.html", "/stats/zaps", "Receipt amounts (unverified)", body, place="Statistics",
                  json=ZAPS_JSON, cli=ZAPS_CLI, state="a token holder, v0.10: receivers of one month")


def zaps_skip_page():
    body = (zaps_head()
            + W.notice("note", f"Kind {d(9735)} is not collected by this installation (level <code>skip</code>)",
                       "Zap receipts are not stored, so there is no amount to count. Receipt amounts need kind "
                       f"{d(9735)} at <code>lean</code> or <code>full</code>: the amount and the zap request are in its "
                       "tags.",
                       "A raised level applies to new events and imports. Edit the file, check it, restart collect.",
                       ways=['[collect.kinds] "9735" = "lean"', "bigbrotr config check", AN.RESTART])
            + W.block("receivers", f"Receivers, {d(S.MONTH)}",
                      W.say(W.unknown("not collected") + f": kind {d(9735)} has level <code>skip</code>, so the view has "
                                                         "no row."),
                      source=W.src(["bb.zap_month"], json=ZAPS_JSON, sql=ZAPS_SQL)))
    return W.Page("stats-zaps-skip.html", "/stats/zaps", "Receipt amounts (unverified)", body, place="Statistics",
                  json=ZAPS_JSON, cli=ZAPS_CLI, state="kind 9735 not collected (level skip)")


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
def v010_questions():
    top = reach_order(S.REACH)[0]
    return [("relay-reach", "Relay reach", "availability and open time per relay, from this installation",
             f"30 days, clearnet: {n(MEASURED)} relays measured; the most available {AN.host(top[0])} {share(top)}"),
            ("zaps", "Receipt amounts (unverified)", "the amounts that zap receipts state",
             f"{d(S.MONTH)}: {W.pct(TOP10)} of the receipts signed by {n(10)} servers")]


def index_page():
    """/stats at v0.10: the blocks of v0.8, then the questions of v0.10 (web.md:74). /rank is a place of its own."""
    block = W.block("v010", "Reach and receipts",
                    AN.questions_table(v010_questions())
                    + W.say("Reach is measured from this installation only. Receipt amounts are claims of their "
                            "publishers, not payments."),
                    source=W.src(["bb.relay_reach(days)", "bb.zap_month"], words="each answer is a field of its question's document",
                                 sql="SELECT tbl, done_ins, state\nFROM bb.derived_state\nWHERE tbl IN ('relay_reach', "
                                     "'zap_month')\nORDER BY tbl;"))
    body = AN.index_head() + W.grid(*AN.index_blocks(), block, cls="qsets")
    return W.Page("stats-v010.html", "/stats", "Statistics", body, place="Statistics",
                  state="the questions of v0.10 added")


def pages():
    return [index_page(), reach_page(), reach_list_page(), reach_census_off_page(), relays_reach_page(), relay_reach_page(),
            zaps_page(), zaps_skip_page(), author_rank_page(), author_no_seeds_page(), author_over_bound_page()]
