"""Comparing relays (`/relays/compare?r=<url>&r=<url>`): two to four relays side by side (web.md#compare). It is the
third tab of Relays and the target of the form "Compare the ticked relays" of the relay list. One column per relay,
one row per fact, in the six groups of the fact sheet of the relay page; each number keeps its own base. Under the
table: the overlap of each pair in words, and the health of 30 days, one strip under the other on one time axis.

The page has no document of its own: per relay it reads `/v1/relays/{relay}` and `/v1/stats/relays/{relay}` (the
documents of `bigbrotr relay show` and `bigbrotr stats relay`), per pair `/v1/stats/overlap?relay_a=&relay_b=`.

Files: relays-compare.html (three relays of one network), relays-compare-networks.html (two networks: a time is not
compared across networks; one relay that is not in the registry; a pair outside the stored set),
relays-compare-empty.html (no relay given: how many the page takes).
"""
import sample as S
import web as W
from routes import relay as RL
from routes import relays as RS
from web import SEP, a, d, n, q

DAMUS, NOS, PRIMAL = "wss://relay.damus.io", "wss://nos.lol", "wss://relay.primal.net"
UNKNOWN_TYPED = "wss://relay.example.com/nostr"
# what the relay page of each relay shows, for the rows that the list does not hold: the open success of 7 days
# (ok, attempted), the read median of 24 h in ms, the share of its events from authors who declare it, the country
MORE = {
    DAMUS: dict(success=(331, 336), read=131, declared_share=0.62, country="US", max_limit=500, first=0.121),
    NOS: dict(success=(336, 336), read=150, declared_share=0.58, country="DE", max_limit=500, first=0.094),
    PRIMAL: dict(success=(334, 336), read=96, declared_share=0.71, country="US", max_limit=1000, first=0.158),
    S.ONION: dict(success=(46, 48), read=2402, declared_share=0.44, country=None, max_limit=500, first=0.002),
}
# the health of 30 days of each relay: the rounds of each closed day by outcome (the relay page draws them in full)
ROUNDS = {DAMUS: RL.R, NOS: RL._health(21)[0], PRIMAL: RL._health(34, fail_day="12-03")[0],
          S.ONION: RL._health(55, per_day=48, fail_day="11-30")[0]}


def host(url):
    return url.split("://")[1]


def json_of(url):
    scheme, rest = url.split("://")
    return f"/v1/relays/{scheme}/{rest}"


def strip(url):
    """The health of 30 days as one strip: a cell per closed UTC day, in the forms of the lens. Full: every round
    answered. Half: a round failed or was limited. Ring: no round answered. Hatched: no round (the census did not
    run): unknown. The place and the width of a cell are attributes."""
    days, rounds = RL.DAYS, ROUNDS[url]
    uid = "cmp-" + host(url).replace(".", "-")[:24]
    w = 100 / len(days)
    out = [f'<defs><pattern id="pat-{uid}" width="6" height="6" patternUnits="userSpaceOnUse">'
           '<path d="M-1 7L7 -1M-1 1L1 -1M5 7L7 5" class="hl"/></pattern></defs>']
    for i, (day, r) in enumerate(zip(days, rounds)):
        st = f'x="{i * w + 0.15:.3f}%" width="{w - 0.3:.3f}%"'
        if r is None:
            out.append(f'<rect {st} y="0" height="12" class="hatchbox" fill="url(#pat-{uid})"><title>{day:%Y-%m-%d}: no round, unknown</title></rect>')
            continue
        total = sum(r.values())
        tip = f"<title>{day:%Y-%m-%d}: answered {r['answered']} of {total} rounds</title>"
        if r["answered"] == total:
            out.append(f'<rect {st} y="2" height="8" class="cell-full">{tip}</rect>')
        elif r["answered"]:
            out.append(f'<rect {st} y=".5" height="11" class="cell-half">{tip}</rect><rect {st} y="6" height="6" class="cell-halffill">{tip}</rect>')
        else:
            out.append(f'<rect {st} y=".75" height="10.5" class="cell-ring">{tip}</rect>')
    return (f'<svg class="ch ch-band" width="100%" height="12" role="img" aria-label="Health of {W.esc(host(url))}, 30 days, one cell per day">'
            + "".join(out) + "</svg>")


def strips_block(urls):
    def sw(inner, defs=""):
        return f'<svg class="ch ch-key" width="24" height="12" aria-hidden="true">{defs}{inner}</svg>'
    pat = ('<defs><pattern id="pat-key-cmp" width="6" height="6" patternUnits="userSpaceOnUse">'
           '<path d="M-1 7L7 -1M-1 1L1 -1M5 7L7 5" class="hl"/></pattern></defs>')
    key = ('<p class="chart-key">'
           f'<span class="kp">{sw("<rect y=\"2\" width=\"24\" height=\"8\" class=\"cell-full\"/>")}every round answered</span>'
           f'<span class="kp">{sw("<rect x=\".5\" y=\".5\" width=\"23\" height=\"11\" class=\"cell-half\"/><rect y=\"6\" width=\"24\" height=\"6\" class=\"cell-halffill\"/>")}'
           "a round failed or was limited</span>"
           f'<span class="kp">{sw("<rect x=\".75\" y=\".75\" width=\"22.5\" height=\"10.5\" class=\"cell-ring\"/>")}no round answered</span>'
           f'<span class="kp">{sw("<rect width=\"24\" height=\"12\" class=\"hatchbox\" fill=\"url(#pat-key-cmp)\"/>", pat)}'
           "no round: unknown</span></p>")
    rows = "".join(f'<div class="strip"><p class="strip-l">{W.relay_short(u)}</p>{strip(u)}</div>' for u in urls)
    axis = (f'<div class="strip"><p class="strip-l"></p><p class="strip-x"><span>{d("11-09")}</span><span>{d("11-23")}</span>'
            f'<span>{d("12-08")}</span></p></div>')
    return W.block("health", "Health, 30 days", key + f'<div class="strips">{rows}{axis}</div>'
                   + W.cap(f"One cell per closed UTC day, {W.day('2026-11-09')} to {W.day('2026-12-08')}; the rounds of each "
                           "day are on the page of each relay. On 11-21 the census did not run."),
                   aside="one time axis", span=12,
                   source=W.src(["bb.relay_health_day"], json=json_of(urls[0]),
                                sql="SELECT relay_url, day, rounds, answered, limited, failed, refused, unknown\nFROM bb.relay_health_day(relay = '')\n"
                                    "WHERE relay_url IN (" + ", ".join(f"'{u}'" for u in urls) + ")\n  AND day >= today() - 30 AND day < today()\n"
                                    "ORDER BY relay_url, day;"))


def col_head(url):
    """The head of a column: the address as a link. It may break after the scheme, so that two relays fit beside the
    facts on a phone; a long host is cut in the middle, the full address is in the title and in the link."""
    scheme, _, h = url.partition("://")
    cut = h if len(h) <= 36 else f"{h[:10]}…{h[-12:]}"
    path = W.href(W.relay_path(url))
    return f'<a class="colurl" href="{W.esc(path)}" title="{W.esc(url)}">{W.esc(scheme)}://<wbr>{W.esc(cut)}</a>'


def not_known():
    return '<span class="muted">—</span>'


def table(urls, unknown=()):
    """The compare table. A relay that is not in the registry keeps its column: "not known here" in its first row,
    a dash in the others."""
    known = [u for u in urls if u not in unknown]
    one_network = len({S.ROW[u]["network"] for u in known}) == 1 and not unknown

    def row(fn):
        return [fn(S.ROW[u]) if u not in unknown else not_known() for u in urls]

    def more(key, fn):
        return [fn(MORE[u][key]) if u not in unknown else not_known() for u in urls]
    across = '<span class="words muted">not compared across networks</span>'
    health = [RS.health_cell(S.ROW[u]) if u not in unknown else W.unknown("not known here") for u in urls]
    groups = [
        ("Reach", [("Health", health),
                   ("Reachable, 30 d", [RS.reach_cell(u) if u not in unknown else not_known() for u in urls]),
                   ("Open success, 7 days", more("success", lambda v: f"{n(v[0])} of {n(v[1])} rounds")),
                   ("Open, median 24 h", row(RS.open_cell) if one_network else [across] * len(urls)),
                   ("Read, median 24 h", more("read", lambda v: q(f"{v / 1000:.1f}", "s") if v >= 1000 else q(v, "ms"))
                    if one_network else [across] * len(urls))]),
        ("Access", [("Access", row(RS.access_cell)), ("Writes", row(RS.writes_cell)),
                    ("<code>max_limit</code>", more("max_limit", n))]),
        ("Keeps", [("Retention horizon", row(RS.keeps_cell)),
                   (f"Gone with no cause, {d(S.MONTH)}", row(RS.removals_cell))]),
        ("Holds", [("Events seen, 30 d", row(lambda r: n(r["events_30d"]))),
                   (f"On no other relay, {d(S.MONTH)}", row(RS.soh_cell)),
                   ("First to deliver, of new events", more("first", W.pct))]),
        ("Who writes there", [("Declared by", row(lambda r: f"{RS.declared_cell(r)} authors")),
                              ("Of its events, from them", more("declared_share", lambda v: W.pct(v, 0)))]),
        ("Software", [("Software", row(lambda r: f'{d(W.esc(r["software"]))}, as declared')),
                      ("NIPs declared; strong: tested here", row(RS.nips)),
                      ("Place of the address", more("country", lambda v: d(v) if v else '<span class="words muted">an overlay relay has no country</span>'))]),
    ]
    return W.compare([col_head(u) for u in urls], groups, label="The relays side by side")


def overlap_words(pairs):
    """The overlap of each pair in words, from the stored pair of /v1/stats/overlap; a pair outside the stored set
    says so and names the SQL recipe."""
    items = []
    for a_url, b_url, pair in pairs:
        ha, hb = W.relay_short(a_url), W.relay_short(b_url)
        if pair is None:
            items.append(f'{ha} and {hb}: {W.unknown("not in the stored set")}. The overlap table holds the pairs of the '
                         f'{n(1_000)} relays with the most events; for any other pair, '
                         f'<a href="{W.doc("sql-recipes#13")}">SQL recipe 13</a>.')
        else:
            shared, ea, eb = pair
            items.append(f"{W.pct(shared / ea)} of the events of {ha} are also on {hb}; {W.pct(shared / eb)} the other way "
                         f"({n(shared)} shared).")
    return W.block("overlap", f"The same events, {d(S.MONTH)}", '<ul class="changes">' + "".join(f"<li>{x}</li>" for x in items) + "</ul>",
                   aside="by <code>created_at</code>", span=12,
                   source=W.src(["bb.overlap"], json=f"/v1/stats/overlap?month={S.MONTH}&relay_a={pairs[0][0]}&relay_b={pairs[0][1]}",
                                sql="SELECT relay_a, relay_b, shared, events_a, events_b, a_in_b, b_in_a\nFROM bb.overlap\n"
                                    f"WHERE month = '2026-11-01' AND relay_a = '{pairs[0][0]}' AND relay_b = '{pairs[0][1]}';"))


def head(urls, note=""):
    query = "&".join(f"r={u}" for u in urls)
    # the page has no document of its own: its footer names the documents it is made from
    return W.title("Relays") + RS.relays_tabs("compare") + note, query


def pair_of(a_url, b_url):
    i, j = S.OVERLAP_TOP.index(host(a_url)), S.OVERLAP_TOP.index(host(b_url))
    return S.OVERLAP_SHARED[(min(i, j), max(i, j))], S.OVERLAP_EVENTS[i], S.OVERLAP_EVENTS[j]


def lede(urls):
    return W.inline([f"{n(len(urls))} relays side by side", "each number keeps its own base",
                     a("/relays", "tick other relays in the list")], "sub")


def normal():
    urls = [DAMUS, NOS, PRIMAL]
    h, query = head(urls)
    pairs = [(DAMUS, NOS, pair_of(DAMUS, NOS)), (DAMUS, PRIMAL, pair_of(DAMUS, PRIMAL)), (NOS, PRIMAL, pair_of(NOS, PRIMAL))]
    body = (h + lede(urls) + W.provisional("q-113", "q-117", "q-119")
            + W.block("facts", "Side by side", table(urls), aside=f"as of {W.asof()}",
                      source=W.src(["bb.relay", "bb.relay_check_latest", "bb.seen_on_no_other"], json=json_of(DAMUS),
                                   sql="SELECT relay_url, type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url IN ("
                                       + ", ".join(f"'{u}'" for u in urls) + ")\nORDER BY relay_url, type;"))
            + W.grid(overlap_words(pairs), strips_block(urls)))
    return W.Page("relays-compare.html", "/relays/compare", "Compare relays", body, place="Relays", operator=False, public=True,
                  json=[json_of(u) for u in urls] + [f"/v1/stats/overlap?month={S.MONTH}&relay_a={DAMUS}&relay_b={NOS}"],
                  description=f"relay.damus.io, nos.lol and relay.primal.net side by side: health, access, retention, events seen. As of {S.AS_OF:%Y-%m-%d}.",
                  state="three relays of one network, side by side")


def networks():
    urls = [DAMUS, S.ONION, UNKNOWN_TYPED]
    h, query = head(urls)
    note = W.notice("note", f"Not known here: {W.esc(UNKNOWN_TYPED)}",
                    "No relay of the registry has this address, as a relay or as an alias, so its column holds no "
                    "fact. The address was read with the URL rules: scheme and host in lower case, the default port "
                    "removed, the trailing slash removed.",
                    ways=["bigbrotr relay show " + UNKNOWN_TYPED])
    body = (h + lede(urls) + note + W.provisional("q-113", "q-117", "q-119")
            + W.block("facts", "Side by side", table(urls, unknown=(UNKNOWN_TYPED,))
                      + W.cap("A network time is compared only inside one network: a time through a Tor circuit and a time "
                              "on clearnet do not measure the same path. Each relay page shows its own times."),
                      aside=f"as of {W.asof()}",
                      source=W.src(["bb.relay", "bb.relay_check_latest", "bb.seen_on_no_other"], json=json_of(DAMUS),
                                   sql="SELECT relay_url, type, status, reason, ms, at\nFROM bb.relay_check_latest\nWHERE relay_url IN ("
                                       + ", ".join(f"'{u}'" for u in urls[:2]) + ")\nORDER BY relay_url, type;"))
            + W.grid(overlap_words([(DAMUS, S.ONION, None)]), strips_block(urls[:2])))
    return W.Page("relays-compare-networks.html", "/relays/compare", "Compare relays", body, place="Relays", operator=False, public=True,
                  json=[json_of(u) for u in urls[:2]],
                  description=f"Two relays side by side: health, access, retention, events seen. As of {S.AS_OF:%Y-%m-%d}.",
                  state="two networks (no time compared across them), a relay that is not known here, a pair outside the stored set")


def empty():
    fields = "".join(
        f'<div class="f wide"><label for="f-r{i}">Relay {i} <code>r</code></label><input class="field" id="f-r{i}" name="r" type="text" '
        f'placeholder="wss://relay.example.org" spellcheck="false" autocomplete="off"></div>' for i in (1, 2, 3, 4))
    body = (W.title("Relays") + RS.relays_tabs("compare")
            + W.notice("note", "Compare takes two to four relays",
                       f"No relay is given. Tick two to four relays in the {a('/relays', 'list')} and press "
                       "“Compare the ticked relays”, or write their addresses here. The page puts them side by side: "
                       "one column per relay, each number with its own base.")
            + W.form("/relays/compare", [fields], "Compare"))
    return W.Page("relays-compare-empty.html", "/relays/compare", "Compare relays", body, place="Relays", operator=False, public=True,
                  description="Two to four relays side by side: health, access, retention, events seen.",
                  state="no relay given: the page says how many it takes")


def pages():
    return [normal(), networks(), empty()]
