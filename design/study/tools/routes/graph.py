"""The pages and blocks of v0.10 (web.md#stats, #relay-list, #relay, #author, #rank).

Files of reach, zaps and the author's rank: stats-relay-reach.html (`/stats/relay-reach`), stats-relay-reach-list.html
(a relay list in place of the registry), stats-relay-reach-census-off.html (the census is off), stats-zaps.html
(`/stats/zaps`), stats-zaps-skip.html (kind 9735 not collected), relays-reach.html (the relay list with "reach 30 d"),
relay-reach.html (the relay page with "Reach, 30 days"), author-rank.html (the author page with "Rank and counts" and
"Follows gained and lost"), author-rank-no-seeds.html (no `[rank] seeds`), author-rank-over-bound.html (the follow
graph over the memory bound).
"""
import hashlib

import sample as S
import web as W
from routes import author as AU
from routes import relay as RL
from routes import relays as RS
from routes import stats as ST
from web import C, SEP, a, d, n, q


# ---- reach, zaps, the author's rank and follows

# ---------------------------------------------------------------- reach: the parts
REACH_JSON = "/v1/stats/relay-reach?days=30&min_checks=5&network=clearnet"
REACH_CLI = "bigbrotr stats relay-reach --days 30 --min-checks 5 --network clearnet"
REACH_ROW = {r[0]: r for r in S.REACH + S.REACH_TOR}
MIN_CHECKS = 5
CLEARNET = dict((x[0], x[1]) for x in S.NETWORKS)["clearnet"]
MEASURED = CLEARNET - 17                    # the clearnet relays with 5 checks or more in the window


def hours(v):
    """Hours from the seconds of the document: whole hours stay whole, else one decimal."""
    return q(f"{v:,.0f}" if v == int(v) else f"{v:,.1f}", "h")


def share(r):
    """The availability share with its judged and unknown hours in the title; under 5 checks "not measured"."""
    url, reach, unreach, unk, refused, checks = r[:6]
    if checks < MIN_CHECKS:
        return f'<span title="{checks} checks in 30 days, fewer than min_checks {MIN_CHECKS}">{W.unknown("not measured")}</span>'
    judged = reach + unreach
    tip = f"{reach / judged:.1%} of {judged:,.0f} h judged, {unk:,.0f} h unknown" + (f", {refused:,.0f} h refused" if refused else "")
    return f'<span title="{tip}">{W.pct(reach / judged)}</span>'


def latency(ms):
    return q(f"{ms / 1000:.1f}", "s") if ms >= 1000 else q(ms, "ms")


REACH_COLS = [C("Relay", "key"), C("Availability", "val", r=True), C("Judged", "num", k="judged"),
              C("Unknown", "num", k="unknown"), C("Refused", "num", k="refused"), C("Checks", "num", k="checks"),
              C("Open p50", "num", k="open p50", br=True), C("Read p50", "num", k="read p50"),
              C("Values", "num", k="values")]


def reach_rows(rows):
    out = []
    for r in rows:
        url, reach, unreach, unk, refused, checks, open_ms, read_ms, values = r
        cdn = (S.ROW.get(url) or {}).get("cdn")
        edge = f' <span class="muted" title="the time to the edge of {W.esc(cdn)}, not to the relay">edge</span>' if cdn else ""
        out.append([RS.relay_cell(url), share(r), hours(reach + unreach), hours(unk), hours(refused), n(checks),
                    latency(open_ms) + edge, latency(read_ms), n(values)])
    return out


def reach_form(network="clearnet"):
    return ST.qform("/stats/relay-reach", [
        W.field("days", "Days", value="30", hint="the trailing window of closed days"),
        W.field("min_checks", "Fewest checks", value=str(MIN_CHECKS), hint="fewer: “not measured”"),
        ST.select("network", "Network", ["clearnet", "tor", "i2p", "loki"], network)],
        extra='<p class="hint">No <code>as_of</code>: relay reach keeps only its last state, one row per relay and day.</p>')


def network_filter(current="clearnet"):
    return W.filters([("network", [(nw, f"/stats/relay-reach?network={nw}", nw == current, k) for nw, k, _, _ in S.NETWORKS])])


def reach_sql(network="clearnet"):
    return ("SELECT x.relay_url, x.reachable_s, x.unreachable_s, x.unknown_s, x.refused_s, x.availability,\n"
            "       x.checks, x.open_ms_p50, x.read_ms_p50, x.latency_values\n"
            "FROM bb.relay_reach(days = 30) AS x\nJOIN bb.relay AS r ON r.url = x.relay_url\n"
            f"WHERE r.network = '{network}'\nORDER BY x.availability DESC, x.relay_url;")


def reach_cite(denom):
    return ST.cite("relay-reach", "days 30, min_checks 5, network clearnet", denom,
                   "relay-reach --days 30 --min-checks 5 --network clearnet").replace(f" --as-of {S.COMPLETE_TO}", "")


def reach_words(of_list=None):
    whole = of_list or "the relays this installation collects"
    return W.say(f"Availability is the reachable time over the judged time, from this installation: reachable over "
                 f"reachable plus unreachable. Time with health <code>unknown</code>, before the first health, in a round "
                 f"with status <code>unknown</code>, and while this installation was paused by a refusal is left out of "
                 f"both and printed beside the share. Latency is the median of the census <code>open</code> and "
                 f"<code>read</code> times of the window; it compares only inside one network, because a Tor circuit "
                 f"adds seconds that say nothing about the relay. No number combines the two. Among {whole}.")


def reach_page():
    first, last = S.REACH_DAYS
    rows = S.REACH
    body = (ST.head("Relay reach, 30 days", REACH_JSON, f"days {W.day(first)} to {W.day(last)}", "from this installation",
                    "availability and latency apart, never one score")
            + reach_form() + network_filter()
            + W.block("clearnet", f'Clearnet relays <span class="n">{n(CLEARNET)}</span>',
                      reach_words()
                      + W.table(REACH_COLS, reach_rows(rows), size="wide", dense=True)
                      + W.cap(f"Availability: hover a share for its judged and unknown hours. Under {d(MIN_CHECKS)} checks in "
                              "the window the share reads “not measured”, never 0. Refused: the time whose latest "
                              "round said the relay refused this installation (wss://relay.nostr.bg refuses it since "
                              f"{W.day('2026-11-24')}); it is not unreachable. Edge: a relay behind a CDN answers from the "
                              "edge of the CDN.")
                      + W.pager(f"1–{len(rows)} of {n(CLEARNET)}{SEP}sorted by availability, then URL",
                                "/stats/relay-reach?network=clearnet&cursor=eyJrIjpbMC41NzQzLCJ3c3M6Ly9yZWxheS5leGFtcGxlLm5ldCJdfQ"),
                      aside=f"{n(MEASURED)} measured{SEP}{n(CLEARNET - MEASURED)} with fewer than {d(MIN_CHECKS)} checks",
                      source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))
            + reach_cite(f"relays measured {MEASURED:,} of {CLEARNET:,} collected (clearnet)"))
    return W.Page("stats-relay-reach.html", "/stats/relay-reach", "Relay reach", body, place="Statistics", json=REACH_JSON,
                  cli=REACH_CLI, state="a token holder, v0.10: the clearnet table")


LIST_N = 3


def reach_list_page():
    """A relay list in place of the registry: every network-wide word becomes "of the N relays this installation
    collects" (web.md#states)."""
    first, last = S.REACH_DAYS
    rows = [REACH_ROW[u] for u in ("wss://nos.lol", "wss://relay.primal.net", "wss://relay.damus.io")]
    of_list = f"the {n(LIST_N)} relays this installation collects"
    body = (ST.head("Relay reach, 30 days", REACH_JSON, f"days {W.day(first)} to {W.day(last)}", "from this installation",
                    f"of the {n(LIST_N)} relays this installation collects")
            + reach_form()
            + W.block("list", f'Clearnet relays <span class="n">{n(LIST_N)}</span>',
                      reach_words(of_list)
                      + W.table(REACH_COLS, reach_rows(rows), size="wide", dense=True)
                      + W.cap("This installation collects a list of relays (<code>[collect] relays</code>), not the "
                              "network: no other relay is measured here."),
                      aside=f"of the {n(LIST_N)} relays this installation collects",
                      source=W.src(["bb.relay_reach(days)", "bb.relay"], json=REACH_JSON, sql=reach_sql()))
            + reach_cite(f"relays measured 3 of the 3 relays this installation collects"))
    return W.Page("stats-relay-reach-list.html", "/stats/relay-reach", "Relay reach", body, place="Statistics",
                  json=REACH_JSON, cli=REACH_CLI, state="a relay list of 3 relays in place of the registry")


def reach_census_off_page():
    first, last = S.REACH_DAYS
    body = (ST.head("Relay reach, 30 days", REACH_JSON, f"days {W.day(first)} to {W.day(last)}")
            + W.notice("note", "Reach: not measured by this installation",
                       "The census is off (<code>[census] enabled = false</code>), so no relay is checked from here: there "
                       "is no health over time and no open or read time to take a median of. The collection data stay on "
                       f"the {a('/relays', 'relay pages')}.",
                       ways=["bigbrotr config check"])
            + W.block("clearnet", "Clearnet relays",
                      W.say(W.unknown("not measured by this installation") + ": the census is off."),
                      source=W.src(["bb.relay_reach(days)"], json=REACH_JSON)))
    return W.Page("stats-relay-reach-census-off.html", "/stats/relay-reach", "Relay reach", body, place="Statistics",
                  json=REACH_JSON, cli=REACH_CLI, state="the census is off")


# ---------------------------------------------------------------- reach on the relay list
REACH_LIST_COLS = (RS.COLS[:2] + [C("Reach<br>30 d", "val", k="reach 30 d")] + RS.COLS[2:])


def reach_list_table():
    rows = []
    for r in S.RELAY_ROWS:
        x = REACH_ROW.get(r["url"])
        rtt = RS.rtt_cell(r)
        if x and x[5] >= MIN_CHECKS:
            rtt = f'<span title="open, median of 30 d: {x[6]:,} ms of {x[8]:,} values">{rtt}</span>'
        rows.append([RS.relay_cell(r["url"]), RS.health_cell(r), share(x) if x else W.unknown("not measured"), rtt,
                     W.big(r["events_30d"]), RS.soh_cell(r), RS.removals_cell(r), RS.history_cell(r), RS.check_cell(r),
                     f'{d(W.esc(r["software"]))}{SEP}{RS.nips(r)}'])
    return W.table(REACH_LIST_COLS, rows, form="list", size="xl", dense=True, extra_cls="relays")


def relays_reach_page():
    query = RS.QUERY
    src = W.src(["bb.relay", "bb.relay_check_latest", "bb.relay_reach(days)"], json=f"/v1/relays?{query}",
                sql="SELECT r.url, r.state, r.health, x.availability, x.open_ms_p50\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_reach(days = 30) AS x ON x.relay_url = r.url\n"
                    "WHERE r.state = 'active'\nORDER BY r.url;")
    body = (RS.head("collected")
            + RS.filter_rows("collected", current={"state": ["active"], "network": ["clearnet", "tor"]})
            + RS.counts_line()
            + W.block("list", f'Collected relays <span class="n">{n(RS.MATCH)}</span>',
                      RS.match_line(RS.MATCH, f"/v1/relays?{query}&format=csv") + reach_list_table()
                      + RS.heads_note()
                      + W.cap(f"Reach 30 d: the availability of {a('/stats/relay-reach', 'relay reach')}, from this "
                              "installation; its title gives the judged and unknown hours. The title of the RTT cell gives "
                              "the open median of the same 30 days. The column sorts by availability; latency sorts only "
                              "inside one network filter. No column combines the two.")
                      + W.pager(f"1–{len(S.RELAY_ROWS)} of {n(RS.MATCH)}{SEP}sorted by seen 30 d, then URL",
                                f"/relays?{query}&cursor=eyJrIjpbIndzczovL25vc3RyLm94dHIuZGV2Il19"),
                      aside="each word from this installation", source=src))
    return W.Page("relays-reach.html", "/relays", "Relays", body, place="Relays", json=f"/v1/relays?{query}",
                  cli="bigbrotr relay list --state active --network clearnet,tor --sort events_30d",
                  state="v0.10: the relay list with reach 30 d")


# ---------------------------------------------------------------- reach on the relay page
def reach_block(url=S.RELAY):
    url_, reach, unreach, unk, refused, checks, open_ms, read_ms, values = REACH_ROW[url]
    judged = reach + unreach
    parts = [(reach, "ok", "reachable"), (unreach, "err", "unreachable"), (unk, "unknown", "unknown"),
             (refused, "none", "refused")]
    meter = "".join(f'<i class="{c}" style="flex:{v} 1 0" title="{w} {v:,.1f} h"></i>' for v, c, w in parts if v)
    key = ('<p class="chart-key meter-key">'
           + "".join(f'<span class="kp"><i class="sw {c}"></i>{w} {hours(v)}</span>' for v, c, w in parts) + "</p>")
    body = (W.figs([("Availability", W.pct(reach / judged), f"of {hours(judged)} judged{SEP}{hours(unk)} unknown"),
                    ("Open, median", latency(open_ms), f"of {n(values)} values"),
                    ("Read, median", latency(read_ms), f"of {n(values)} values")], "Reach in short")
            + f'<div class="meter reach" role="img" aria-label="The 720 hours of the window: reachable, unreachable, '
              f'unknown, refused">{meter}</div>' + key
            + W.say(f"Two numbers from this installation, never one score. The open and read medians compare only with "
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
            + W.grid(RL.health_block(), reach_block(), RL.latest_checks(), RL.nip11_block(), RL.seen_block(),
                     RL.soh_block(), RL.removals_block(), RL.history_block(), RL.delay_block(), RL.sessions_block()))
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
    c, s = pair
    return "–" if not c else f'{n(c)} <span class="muted">·</span> {sats(s)}'


def zap_rows():
    rows = []
    for i, (name, rec, total, med, inv, rep, impl, self_, recv) in enumerate(ZAPS):
        h = hexkey(f"zap-receiver-{i}")
        who = a(f"/authors/{h}", (f'<span class="d">{W.esc(name)}</span> ' if name else "") + W.short(h))
        rows.append([who, n(rec), sats(total), sats(med), apart(self_), apart(recv), n(impl), n(inv), n(rep)])
    return rows


ZAP_COLS = [C("Receiver", "key"), C("Receipts", "num", r=True), C("Sum", "num", k="sum", br=True),
            C("Median", "num", k="median"), C("Self", "val", k="self"), C("Receiver-signed", "val", k="receiver-signed"),
            C("Implausible", "num", k="implausible", br=True), C("Invalid", "num", k="invalid"),
            C("Repeated", "num", k="repeated")]


def zaps_head():
    return (W.title("Receipt amounts (unverified)", json=ZAPS_JSON,
                    sub=[a("/stats", "Statistics"), f"complete to {W.day(S.COMPLETE_TO)}"])
            + W.say("A receipt is a claim of its publisher: BigBrotr does not ask the receiver's LNURL server and does not "
                    "check the signature of the zap request inside it.", ).replace('class="say"', 'class="say claim"', 1))


def zaps_page():
    form = ST.qform("/stats/zaps", [
        W.field("month", "Only one month", value=S.MONTH),
        W.field("since", "Created from", placeholder="2026-06"),
        W.field("until", "Created to", placeholder=S.MONTH),
        ST.select("target_type", "Target", ["p", "e", "P"], "p")],
        extra='<p class="hint"><code>p</code> the receiver, <code>e</code> the zapped event, <code>P</code> the stated '
              'sender.</p>')
    tt = W.filters([("target", [("receivers <code>p</code>", "/stats/zaps?month=2026-11&target_type=p", True, None),
                                ("zapped events <code>e</code>", "/stats/zaps?month=2026-11&target_type=e", False, None),
                                ("stated senders <code>P</code>", "/stats/zaps?month=2026-11&target_type=P", False, None)])])
    body = (zaps_head()
            + W.lede(f"<b>{W.pct(TOP10, 0)} of these receipts were signed by {n(10)} servers.</b> The sums say more about "
                     "those servers than about the network.")
            + form + tt
            + W.block("receivers", f"Receivers, {d(S.MONTH)}",
                      W.table(ZAP_COLS, zap_rows(), size="wide", dense=True)
                      + W.cap(f"Sum and median count only the receipts that pass every check and fall in no class below; "
                              f"the median is beside every sum. Self: the stated sender is the receiver. Receiver-signed: "
                              f"the receiver signed the claim of its own income. Implausible: an invoice above "
                              f"{q('1,000,000', 'sats')}, in no sum. Invalid: no valid amount, or a zap request that does not "
                              "match the receipt. Repeated: an invoice counted before. Amounts in sats; the document gives "
                              "msat.")
                      + W.pager(f"1–{len(ZAPS)} of {n(84_118)} receivers{SEP}sorted by receipts, then key",
                                "/stats/zaps?month=2026-11&target_type=p&cursor=eyJrIjpbNDA5MCwiYjFmNCJdfQ"),
                      aside=f'<code>"verified": false</code>{SEP}by <code>created_at</code> month of the receipt',
                      source=W.src(["bb.zap_month", "bb.zap_signer_month"], json=ZAPS_JSON,
                                   sql="SELECT target, receipts, msat, msat_median, self_n, self_msat, recv_n, recv_msat,\n"
                                       "       implausible, invalid, repeated\nFROM bb.zap_month\n"
                                       "WHERE month = 202611 AND target_type = 'p'\nORDER BY receipts DESC, target\nLIMIT 50;"))
            + ST.cite("zaps", "2026-11, target_type p",
                      f"relays covered {S.COVERAGE_MONTH['relays_covered']:,} of {S.COVERAGE_MONTH['relays_collected']:,} (2026-11)",
                      "zaps --month 2026-11 --target-type p"))
    return W.Page("stats-zaps.html", "/stats/zaps", "Receipt amounts (unverified)", body, place="Statistics",
                  json=ZAPS_JSON, cli=ZAPS_CLI, state="a token holder, v0.10: receivers of one month")


def zaps_skip_page():
    body = (zaps_head()
            + W.notice("note", f"Kind {d(9735)} is not collected by this installation (level <code>skip</code>)",
                       "Zap receipts are not stored, so there is no amount to count. Receipt amounts need kind "
                       f"{d(9735)} at <code>lean</code> or <code>full</code>: the amount and the zap request are in its "
                       "tags.",
                       f'To collect it, write <code>"9735" = "lean"</code> under <code>[collect.kinds]</code>, then '
                       "<code>./bigbrotr config check</code>. History brings the older receipts as its sessions cover "
                       "them.",
                       ways=["bigbrotr config check"])
            + W.block("receivers", f"Receivers, {d(S.MONTH)}",
                      W.say(W.unknown(f"not collected") + f": kind {d(9735)} has level <code>skip</code>."),
                      source=W.src(["bb.zap_month"], json=ZAPS_JSON)))
    return W.Page("stats-zaps-skip.html", "/stats/zaps", "Receipt amounts (unverified)", body, place="Statistics",
                  json=ZAPS_JSON, cli=ZAPS_CLI, state="kind 9735 not collected (level skip)")


# ---------------------------------------------------------------- the author's rank and follows
SEED = "npub18mcvqf2v8e0k3uuzd3xn9w5aqwzx2kq0w6k0w8e3hkm0x4f7t2jsumg0"
COUNTS = {"followers": 1873, "muted_by": 12, "reports_recd": 3, "reports_sent": 0, "posts": 1102, "replies": 101,
          "reactions_recd": 4210, "first_created_at": 1672531201}
RUN = {"run": 412, "nodes": 6_728_225, "listed": 6_201_110, "dangling": 527_115, "edges": 50_676_898}
RANK_SQL = (f"SELECT position, rank, score, followers\nFROM bb.rank\nWHERE pubkey = '{S.PUBKEY}';\n\n"
            "SELECT run, as_of, seeds, nodes, listed, dangling, edges\nFROM bb.rank_runs\nWHERE converged = 1\n"
            "ORDER BY run DESC\nLIMIT 1;")


def counts_part(cut):
    c = COUNTS
    return (W.figs([("Followers", n(c["followers"]), "in-edges of the run's graph" if cut == "run" else f"current kind {d(3)} lists"),
                    ("Muted by", n(c["muted_by"]), f"current public kind {d(10000)} lists"),
                    ("Posts", n(c["posts"]), f"kind {d(1)} with no <code>e</code> tag"),
                    ("Reactions received", n(c["reactions_recd"]), f"kind {d(7)} of other authors")], "Measured counts")
            + W.facts([("replies", n(c["replies"]), f"kind {d(1)} with an <code>e</code> tag"),
                       ("reports", f"{n(c['reports_recd'])} received{SEP}{n(c['reports_sent'])} sent", f"kind {d(1984)}"),
                       ("first created_at", AU.when(c["first_created_at"])),
                       ("cut", f"ins ≤ {W.day(S.COMPLETE_TO)}",
                        f"the cut of run {d(RUN['run'])}" if cut == "run" else "the last closed day")]))


def run_line():
    r = RUN
    seed = f'<span class="d" title="{SEED}">{SEED[:9]}…{SEED[-4:]}</span>'
    return W.say(f"Run {d(r['run'])}{SEP}cut ins ≤ {W.day(S.COMPLETE_TO)}{SEP}seeds: {a('/authors/' + SEED, seed)}"
                 f"{SEP}{n(r['nodes'])} nodes{SEP}{n(r['listed'])} with a stored list{SEP}{n(r['dangling'])} with no "
                 f"out-edge{SEP}{n(r['edges'])} edges.")


def rank_part():
    return ('<h3 class="sub-h">Rank</h3>'
            + W.figs([("Scaled rank", f'{n(41)} <span class="unit">of</span> {n(100)}', "scaled: 0 at or under 1/nodes, 100 at the top"),
                      ("Position", n(20_518), f"of {n(RUN['nodes'])} nodes"),
                      ("Score", d("0.0000031"), "personalized PageRank")], "Rank of the newest converged run")
            + run_line()
            + W.say("<b>An opinion from the point of view of these seeds.</b> The rank says how close this key is to the "
                    "seeds in the follow lists that this installation stored; the counts above are measured. "
                    f"{a('/rank', 'The ranking')}."))


def rank_absent(words, why, ways):
    return ('<h3 class="sub-h">Rank</h3>'
            + W.say(W.unknown(words)) + W.say(why)
            + '<p class="ways">Ways forward:' + "".join(f"<code>{W.esc(w)}</code>" for w in ways) + "</p>")


def rank_block(rank_html, cut="run"):
    return W.block("rank", "Rank and counts", counts_part(cut) + rank_html,
                   aside="measured counts first; the rank is an opinion of the seeds", span=12,
                   source=W.src(["bb.author_counts", "bb.mutes", "bb.rank", "bb.rank_runs"], json=AU.JSON, sql=RANK_SQL))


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
                                    f"       countIf(t_to < toUnixTimestamp('2026-12-09')) AS lost\nFROM bb.follow_span\n"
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
        rank_absent("no ranking: set [rank] seeds, for example your own key",
                    "With no seeds there is no ranking job and no rank. The counts stay; their cut is the last closed "
                    "day, and followers come from the current follow lists.",
                    ["bigbrotr config check"]),
        "day", "author-rank-no-seeds.html", "no seeds: the counts stay, no rank")


def author_over_bound_page():
    return author_with(
        rank_absent(f"the follow graph is over the memory bound",
                    f"{n(9_104_220)} keys, {n(71_402_118)} edges; need {q(504, 'MB')}, bound {q(375, 'MB')}. The job "
                    "counts keys and edges before it loads the graph, and does not run over the bound. The bound is "
                    "<code>memory</code> / 16; the counts stay.",
                    ["bigbrotr status", "bigbrotr config check"]),
        "day", "author-rank-over-bound.html", "the follow graph over the memory bound: the counts stay, no rank")


def pages():
    return [reach_page(), reach_list_page(), reach_census_off_page(), relays_reach_page(), relay_reach_page(),
            zaps_page(), zaps_skip_page(), author_rank_page(), author_no_seeds_page(), author_over_bound_page()]
