"""The relay list (`/relays`), two views of one list (web.md#relay-list). Directory answers what a relay offers, for a
person who chooses a relay: does it answer, how fast from here, does it take writes, does it keep events, who writes
there. Collection answers what this installation has from it. An anonymous reader opens on the directory, a token
holder on the collection. Two scopes: `collected`, the relays that collect reads now, and `known`, every relay of the
registry.

The directory is sorted by the reachable share. The columns "access", "writes", "keeps" and "declared by" are fields
provisional in the list item: they are drawn with mock values, and a column whose field is not in the document of the
release is not drawn. relays-before-reach.html is the directory of a release before relay reach has data: the columns
that the list item has today, sorted by the events seen in 30 days.

Files: relays.html (the directory, an anonymous reader), relays-before-reach.html, relays-collection.html (the
collection, a token holder), relays-known.html (scope known), relays-census-off.html (the census is off: health and
checks are not measured by this installation), relays-census-behind.html, relays-monitor-only.html (collect is off:
scope collected is empty, the list opens on scope known).
"""
import re

import sample as S
import signs
import web as W
from routes import coverage as COV
from web import C, SEP, a, d, n, q

BASE_Q = "scope=collected&network=clearnet,tor"
DIR_QUERY = f"view=directory&{BASE_Q}&sort=reachable_share"
OLD_QUERY = f"view=directory&{BASE_Q}&sort=events_30d"
QUERY = f"view=collection&{BASE_Q}&state=active&sort=events_30d"
# the next page starts after the last row of this one: its sort key (events_30d, then URL) and the filter hash
_LAST = min(S.RELAY_ROWS, key=lambda r: (r["events_30d"], [-ord(c) for c in r["url"]]))
LAST_CURSOR = W.cursor([_LAST["events_30d"], _LAST["url"]], "a3e7")
REACH_ROW = {r[0]: r for r in S.REACH + S.REACH_TOR}       # relay reach of the last 30 closed days (bb.relay_reach)


def reach_share(url):
    _, reach, unreach, *_ = REACH_ROW[url]
    return reach / (reach + unreach)


_LAST_DIR = min(S.RELAY_ROWS, key=lambda r: (reach_share(r["url"]), [-ord(c) for c in r["url"]]))
DIR_CURSOR = W.cursor([round(reach_share(_LAST_DIR["url"]), 4), _LAST_DIR["url"]], "5d1c")
# the census is off (web.md#states): the words of /v1/meta, and the commands that start the census again
CENSUS_OFF = ('The census is off (<code>surfaces.census</code> is <code>"off"</code> in <code>/v1/meta</code>): the '
              "<code>census</code> role does not run, so no relay is checked from here.")
CENSUS_WAYS = ["docker compose up -d --no-recreate census", "bigbrotr status census"]
KNOWN_QUERY = "view=collection&scope=known&network=tor&sort=relay"
SORT_UNEXPLAINED = f"/relays?view=collection&{BASE_Q}&state=active&sort=unexplained_share"
MATCH = S.COLLECTED - 5                     # the collected relays on clearnet and Tor: not the 4 i2p and 1 loki
HEALTH_RULE = ("the word that the census wrote: up when the relay answered and no 3 rounds in a row failed since; down after "
               "3 failed rounds in a row (unreachable from this installation); unknown: no round with a result yet, or the "
               "last check is older than 3 × its interval. The failed checks of an up relay in the last 24 h are under its "
               "word. Latency never enters it")


def relay_cell(url, flag=None):
    """The address of a relay in the first column: an onion host may break anywhere, a short host never. flag: one
    line under the name, only when true."""
    out = W.relay(url)
    out = out.replace('class="h"', 'class="h any"') if len(url.split("://")[1]) > 36 else out
    return out + (f'<span class="flagline">{flag}</span>' if flag else "")


def nips(r, census=True):
    """The NIPs that the relay declares; a NIP that this installation saw work is in the strong weight."""
    if not r["declared"]:
        return ""
    return '<span class="nips d">' + " ".join(f"<b>{x}</b>" if x in r["tested"] else str(x) for x in r["declared"]) + "</span>"


def software_cell(r):
    return f'{d(W.esc(r["software"]))}<span class="under">{nips(r)}</span>'


def under(words):
    """A second line in a cell: the base of a share, the word "tor" or "edge" under a time."""
    return f'<span class="under">{words}</span>'


def health_cell(r, census=True):
    """The health word from the census, or the refusal line in its place (census.md#reading, unchanged)."""
    if r.get("refuses_since"):
        return (W.unknown("refuses this installation")
                + under(f'since {W.day(r["refuses_since"])}{SEP}{W.esc(r["refusal"])}{SEP}host paused until {d(r["next_try"])}'))
    if r.get("failing"):
        failed, checks = r["failing"]
        word = f'<span class="state part">{signs.state_sign("part")}{W.esc(r["health"])}</span>'
        return word + under(f"{n(failed)} of {n(checks)} failed")
    word = W.lens("relay_health", r["health"])
    if r["health"] == "down":
        word = f'<span title="unreachable from this installation">{word}</span>'
    return word


def open_cell(r):
    """Open, median 24 h. A latency is compared only inside one network: a Tor relay says "tor" under its value, a
    relay behind a CDN says "edge", because that time is to the edge of the CDN."""
    if r["rtt"] is None:
        return '<span class="muted">—</span>' + under("none in 24 h")
    v = q(f'{r["rtt"] / 1000:.1f}', "s") if r["rtt"] >= 1000 else q(r["rtt"], "ms")
    note = "tor" if r["network"] == "tor" else f'edge of {W.esc(r["cdn"])}' if r["cdn"] else ""
    return v + (under(note) if note else "")


rtt_cell = open_cell


def mega(v):
    """One form for a column of counts between 0.1 M and 100 M: three figures, "31.4 M", "6.14 M", "0.41 M"."""
    s = f"{v / 1e6:.1f}" if v >= 1e7 else f"{v / 1e6:.2f}"
    return f'<span class="q" title="{v:,}">{s}<span class="unit">{W.NB}M</span></span>'


def soh_cell(r):
    events, share, (yes, no, unk) = r["soh"]
    tip = f"{events:,} events: the author declares the relay for {yes:,}, does not for {no:,}, unknown for {unk:,}"
    return f'<span title="{tip}">{W.pct(share)}</span>'


small_pct = W.pct          # a share under 0.1 % has two significant digits, so it never reads as zero (web.md#conventions)


def removals_cell(r):
    """Gone with no cause in the record: the share of the ids audited, with its base under it (web.md#relay-list)."""
    if r["removals"] is None:
        return W.unknown("not audited")
    unexplained, audited = r["removals"]
    return f'{small_pct(unexplained / audited)}' + under(f"of {W.big(audited)} ids")


def history_cell(r):
    frm, ratio, last = r["history"]
    if any((r["url"], m) in COV.BANDS for m in ("req", "neg")):          # the same numbers as the coverage page; the last status is the one of
        frm, ratio = COV.history_of(r["url"])   # the latest closed history session (history.last_status)
    out = f'{W.pct(ratio)}' + under(f'from {W.day(frm)}' + (f'{SEP}last {W.lens("session_status", last)}' if last != "ok" else ""))
    return out


def age(s):
    """A relative time, "2 min" or "5 h 30 min": the digits mono, the units in the text face."""
    parts = s.split(" ")
    return " ".join(q(parts[i], parts[i + 1]) for i in range(0, len(parts), 2))


def check_cell(r):
    """The age of the latest check that ran (last_check_ms) and its reason (last_check_reason); a relay in a refusal
    pause shows its last check before the pause, and the refusal line."""
    out = age(r["check"])
    if r.get("paused_until"):
        out += under(f'waiting (rate limit) until {d(r["paused_until"])} ({W.esc(r["refusal"])})')
    elif r.get("reason"):
        # the words in the text face; a time or a day in them is a value
        rs = re.sub(r"(\d{4}-\d{2}-\d{2}|\d{2}:\d{2}Z)", lambda m: d(m.group(1)), W.esc(r["reason"]))
        out += under(rs)
    return out


def access_cell(r):
    return d(S.DIRECTORY[r["url"]]["access"])


def writes_cell(r):
    w = S.DIRECTORY[r["url"]]["writes"]
    return f'<span class="nowrap">{W.unknown("not tested")}</span>' if w is None else f'<span class="words nowrap">{w}</span>'


def keeps_cell(r):
    k = S.DIRECTORY[r["url"]]["keeps"]
    if k is None:
        return f'<span class="nowrap">{W.unknown("not audited")}</span>'
    if k == "no limit":
        return '<span class="words nowrap">no limit seen</span>'
    return f'{q(k[0], "d")}' + under(k[1])


def declared_cell(r):
    return n(S.DIRECTORY[r["url"]]["declared_by"])


# ---------------------------------------------------------------- the head of the page
def relays_tabs(current="list"):
    """Relays has three tabs: the list, the relays by country and network, the comparison."""
    return W.tabs([("List", "/relays", current == "list", None), ("By country and network", "/map", current == "map", None),
                   ("Compare", "/relays/compare", current == "compare", None)], label="Relays")


def addresses(a_, cdn):
    return f"on {n(a_)} addresses and {n(cdn)} CDN addresses"


def totals(monitor=False):
    """The line of totals: `counts` of the document, each relay count with its distinct addresses and its CDN
    addresses beside it. Candidates are not in the list. The second line: what is not a relay of the list, and the
    refusals."""
    known = f"{n(S.KNOWN)} known {addresses(S.KNOWN_ADDRESSES, S.KNOWN_ADDRESSES_CDN)}"
    first = ([known + ", checked by the census"] if monitor else
             [f'{a("/relays", f"{n(S.COLLECTED)} collected")} {addresses(S.ADDRESSES, S.ADDRESSES_CDN)}',
              a("/relays?scope=known", f"{n(S.KNOWN)} known") + f" {addresses(S.KNOWN_ADDRESSES, S.KNOWN_ADDRESSES_CDN)}"])
    second = [f"{n(S.CANDIDATES)} candidates", a("/relays?scope=known&state=alias", f"{n(S.ALIASES)} aliases"),
              f"{n(S.PAUSED)} waiting (rate limit)", f"{n(S.REFUSING)} refuse this installation"]
    return W.inline(first, "sub") + W.inline(second, "sub2")


def head(json, csv=None, current="list", monitor=False):
    twins = f'<a class="twin" href="{W.esc(json)}">JSON</a>'
    out = W.title("Relays", json=json)
    if csv:
        out = out.replace(twins, f'<span class="twin"><a href="{W.esc(json)}">JSON</a>{SEP}<a href="{W.esc(csv)}">CSV</a></span>')
    return out + relays_tabs(current) + totals(monitor)


def presets(view="directory"):
    """Each preset is a query that the API accepts. "Open, answered all week" is drawn when its filter exists."""
    base = f"/relays?view={view}&"
    return W.presets([("Tor", base + "network=tor"), ("NIP-77 tested", base + "nip=77"), ("Search (NIP-50)", base + "nip=50"),
                      ("Paid", base + "requires=payment"), ("Largest", base + "sort=events_30d")])


ORDER = ("view", "scope", "state", "network", "health", "requires", "software", "nip", "sort")


def link(params):
    """/relays with these parameters, in one order."""
    q_ = "&".join(f"{k}={','.join(params[k])}" for k in ORDER if params.get(k))
    return "/relays" + (f"?{q_}" if q_ else "")


def filter_rows(view, scope, census=True, current=None, directory_fields=True):
    """Each link keeps the view, the scope, the other filters and the sort of the page, and changes one filter. The
    filters are those of the API: scope, state, health, network, nip, software, requires, and q. Filters for writes
    and for "keeps" arrive with their fields (web.md#relay-list)."""
    cur = {"view": [view], "scope": [scope], **(current or {})}

    def change(name, values):
        p = dict(cur)
        p[name] = values
        return link(p)

    def opts(name, values, labels=None, first="all"):
        now = cur.get(name, [])
        out = [(first, change(name, []), not now, None)]       # "all" clears the filter, so it is always there
        for v in values:
            sel = v in now
            nxt = [x for x in now if x != v] if sel else now + [v]
            out.append((W.esc((labels or {}).get(v, v)), change(name, nxt), sel, None))
        return out
    rows = [("view", [("Directory", change("view", ["directory"]), view == "directory", None),
                      ("Collection", change("view", ["collection"]), view == "collection", None)]),
            ("scope", [("collected", change("scope", ["collected"]), scope == "collected", S.COLLECTED),
                       ("known", change("scope", ["known"]), scope == "known", S.KNOWN)]),
            ("network", opts("network", ["clearnet", "tor", "i2p", "loki"]))]
    if census:
        rows.append(("health", opts("health", ["up", "down", "unknown"])))
    if view == "collection" or not census:
        rows.append(("state", opts("state", ["active", "dormant", "alias", "blocked"])))
    if census:
        rows.append(("requires", opts("requires", ["auth", "payment"])))
        rows.append(("software", opts("software", ["strfry", "khatru", "nostr-rs-relay"])))
        rows.append(("NIP", opts("nip", ["77", "42", "50", "45"], {"77": "77 tested", "42": "42 tested", "50": "50 declared", "45": "45 declared"})))
    hidden = "".join(f'<input type="hidden" name="{k}" value="{",".join(v)}">' for k, v in cur.items() if v)
    find = (f'<dt><label for="f-q">host or name</label></dt><dd><form class="fq" action="/relays" role="search" aria-label="Find a relay in the list">{hidden}'
            '<input class="field" id="f-q" name="q" type="search" placeholder="relay.example.org" spellcheck="false" autocomplete="off">'
            '<button>Find</button></form></dd>')
    out = W.filters(rows)
    return out.replace('<dl class="filters"', '<dl class="filters two" id="filters"').replace("</dl>", find + "</dl>")


def match_line(match, csv, sort_words):
    return W.say(f'{n(match)} match{SEP}sorted by {sort_words}, then URL{SEP}<a href="{W.esc(csv)}">Export CSV</a>')


def th(words, tip):
    return f'<span title="{tip}">{words}</span>'


# ---------------------------------------------------------------- the directory
def reach_cell(url):
    """The cell "Reachable, 30 d": the share, and under it the hours that it rests on; the hours with no result are
    in the title."""
    x = REACH_ROW.get(url)
    if not x or x[5] < 5:
        return W.unknown("not measured")
    _, reach, unreach, unk, refused = x[:5]
    tip = f"{unk:g} h unknown" + (f", {refused:g} h refused" if refused else "")
    return f'<span title="{tip}">{W.pct(reach / (reach + unreach))}</span>' + under(f'of {q(f"{reach + unreach:g}", "h")}')


def dir_cols(reach=True, offers=True, sort="reachable_share"):
    """The columns of the directory. reach: "Reachable, 30 d" (with the data of relay reach). offers: the columns whose
    fields are provisional in the list item (access, writes, keeps, declared by). Without them the list item of today:
    health, the open median, the events seen, the software."""
    def sorted_head(key, words):
        mark = f' {W.signs.use("arrow-down", "ink")}' if sort == key else ""        # the line over the table says the sort in words
        return a(f"/relays?view=directory&{BASE_Q}&sort={key}", words) + mark
    cols = [C('<span class="sr">Compare</span>', "val", k="compare", cls="tickc"), C("Relay", "key", k="", cls="lead"),
            C(th("Health", HEALTH_RULE), "words", k="health", r=True, cls="hc")]
    if reach:
        cols.append(C(sorted_head("reachable_share", "Reachable,<br>30 d"), "num", k="reachable, 30 d"))
    cols.append(C("Open,<br>median 24 h", "num", k="open, median 24 h"))
    if offers:
        cols += [C("Access", "val", k="access"), C("Writes", "val", k="writes"), C("Keeps", "val", k="keeps"),
                 C(sorted_head("declared_authors", "Declared by,<br>authors"), "num", k="declared by, authors")]
    else:
        cols.append(C(sorted_head("events_30d", "Events seen,<br>30 d"), "num", k="events seen, 30 d"))
    cols.append(C(th("Software, NIPs", "the NIPs that the relay declares; in the strong weight: tested here"), "words", k="software, NIPs"))
    return cols


def dir_row(r, reach=True, offers=True):
    """One relay of the directory. The first cell is its box to tick: the form of the list sends the ticked relays to
    the compare page."""
    host = r["url"].split("://")[1]
    flag = S.DIRECTORY[r["url"]].get("flag") if offers else None
    cells = [W.tick("r", r["url"], f"Compare {W.esc(host)}"),
             W.relay_short(r["url"]) + (f'<span class="flagline">{flag}</span>' if flag else ""), health_cell(r)]
    if reach:
        cells.append(reach_cell(r["url"]))
    cells.append(open_cell(r))
    cells += ([access_cell(r), writes_cell(r), keeps_cell(r), declared_cell(r)] if offers else [mega(r["events_30d"])])
    return cells + [software_cell(r)]


def dir_table(rows, cols, size="xl"):
    # the Relay column leads each row of the list form; the box to tick is its last line there
    t = W.table(cols, rows, form="list", size=size, dense=True, extra_cls="relays dir")
    return t.replace('<td class="lead tickc">', '<td class="tickc" data-k="compare">')


def columns_count(reach=True, offers=True, view="directory"):
    """"What the columns count": the definition of each column, in one closed disclosure under the table."""
    seen = ("Events seen, 30 d", "The events of the last 30 days that were seen on the relay, by <code>created_at</code>. It "
                                 "depends on what could be read there.")
    if view == "collection":
        rows = [("Health", HEALTH_RULE + "."), seen,
                ("On no other relay", f"The share of the relay's events of {d(S.MONTH)} that were seen on no other collected relay, "
                                      f"restricted kinds left out. {n(S.RELAYS_COVERED)} relays covered that month: the base is the "
                                      "same for every row. An event on a relay that is not collected counts here."),
                ("Gone with no cause", f"The events of {d(S.MONTH)} that the relay did not return when an audit asked again, with no "
                                       "removal cause in the record, as a share of the ids that the audit compared there. Removals "
                                       "for the causes that the NIPs allow are on the relay page."),
                ("History covered", "The share of the time since the first window that a closed history session covers. It "
                                    "sums up the sessions, not the presence of events."),
                ("Last check", "The age of the latest census check that ran, and its reason when it failed.")]
    else:
        rows = [("Health", HEALTH_RULE + ".")]
        if reach:
            rows.append(("Reachable, 30 d", "Reachable time over the time with a result, from the census, in the last 30 closed "
                                            "days; under it the hours that it rests on. The hours with no result are unknown, "
                                            "and are in neither part."))
        rows.append(("Open, median 24 h", "The median of the <code>open</code> checks of 24 h: TCP connect to the WebSocket "
                                          "upgrade. A time is compared only inside one network; “edge” is the time to the edge of "
                                          "a CDN, not to the relay."))
        if offers:
            rows += [("Access", "<code>open</code>, <code>auth</code> or <code>payment</code>: what the NIP-11 document states, and "
                                "what the checks saw."),
                     ("Writes", "The write probe: an event from an unknown honest key was accepted; “kept” when it was read back "
                                "later. “not tested”: the probe did not run for this relay."),
                     ("Keeps", "The retention horizon: measured (no older event was returned to an audit), or declared in the "
                               "NIP-11 document. “no limit seen”: the oldest event asked for was returned."),
                     ("Declared by", "The authors whose stored relay list (kind 10002) names the relay as a write relay.")]
        else:
            rows.append(seen)
        rows.append(("Software, NIPs", "As the relay declares them. A NIP in the strong weight was seen to work here."))
    return W.how(rows, title="What the columns count",
                 more=f'Whose view this is, and why another installation sees other numbers: {a("/about", "About")}.')


def phone_filters(words):
    """On a phone the filters stand under the list: one line over the list names what is chosen and leads there."""
    return f'<p class="ponly">{a("#filters", "Filters")}: {words}</p>'


def directory_body(reach=True, offers=True):
    """The directory view. With reach it is sorted by the reachable share; before reach has data by the events seen
    in 30 days."""
    if reach:
        order, sort, sort_words, query, cursor = (lambda r: (-reach_share(r["url"]), r["url"])), "reachable_share", "reachable, 30 d", DIR_QUERY, DIR_CURSOR
    else:
        order, sort, sort_words, query, cursor = (lambda r: (-r["events_30d"], r["url"])), "events_30d", "events seen, 30 d", OLD_QUERY, LAST_CURSOR
    rows = [dir_row(r, reach, offers) for r in sorted(S.RELAY_ROWS, key=order)]
    json = f"/v1/relays?{query.replace('view=directory&', '')}"
    views = ["bb.relay", "bb.relay_check_latest"] + (["bb.relay_reach(days)"] if reach else []) + (
        ["bb.retention_horizon", "bb.relay_declared"] if offers else [])
    src = W.src(views, json=json,
                sql="SELECT r.url, r.health, l.ms AS open_ms\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "WHERE r.state = 'active' AND r.network IN ('clearnet', 'tor') AND r.url = r.canonical_url\nORDER BY r.url;")
    sizes = [(50, f"/relays?{query}", True), (100, f"/relays?{query}&limit=100", False), (500, f"/relays?{query}&limit=500", False)]
    listing = ('<form class="listform" action="/relays/compare" method="get">'
               + dir_table(rows, dir_cols(reach, offers, sort))
               + W.pager('<button class="btn">Compare the ticked relays</button>'
                         f'<span class="hint-i"> two to four</span>', f"/relays?{query}&cursor={cursor}", sizes=sizes)
               + "</form>")
    return ((W.provisional("access and writes in the list item", "q-113", "q-119", "q-144") if offers else "")
            + '<div class="listpage">' + presets()
            + phone_filters("Directory, collected, clearnet and tor")
            + filter_rows("directory", "collected", current={"network": ["clearnet", "tor"], "sort": [sort]})
            + W.block("list", "What each relay offers",
                      match_line(MATCH, f"{json}&format=csv", sort_words) + listing + columns_count(reach, offers),
                      aside=f"1–{len(rows)} of {n(MATCH)}", source=src) + "</div>"), json


DESCRIPTION = (f"{S.COLLECTED:,} collected relays on {S.ADDRESSES:,} addresses and {S.ADDRESSES_CDN} CDN addresses: health, reachable "
               f"share, open time, access, retention and software. As of {S.AS_OF:%Y-%m-%d}.")


def directory():
    body, json = directory_body()
    return W.Page("relays.html", "/relays", "Relays", head(json, f"{json}&format=csv") + body, place="Relays", json=json,
                  operator=False, public=True, description=DESCRIPTION,
                  cli="bigbrotr relay list --network clearnet,tor --sort reachable_share",
                  state="an anonymous reader: the directory view, scope collected, sorted by the reachable share")


def directory_before_reach():
    body, json = directory_body(reach=False, offers=False)
    return W.Page("relays-before-reach.html", "/relays", "Relays", head(json, f"{json}&format=csv") + body, place="Relays", json=json,
                  operator=False, public=True, description=DESCRIPTION,
                  cli="bigbrotr relay list --network clearnet,tor --sort events_30d",
                  state="the directory before relay reach has data: the columns of the list item of today, sorted by events seen")


# ---------------------------------------------------------------- the collection
COLS = [C("Relay", "key"),
        C(th("Health", HEALTH_RULE), "words", k="health", r=True, cls="hc"),
        C(a(f"/relays?{QUERY}", "Events seen,<br>30 d") + f' {W.signs.use("arrow-down", "ink")}',
          "num", k="events seen, 30 d"),
        C(f"On no other relay, {d(S.MONTH)},<br>among {n(S.RELAYS_COVERED)} covering", "num", k=f"on no other relay, {S.MONTH}"),
        C(a(SORT_UNEXPLAINED, f"Gone with no cause,<br>{d(S.MONTH)}"), "num", k=f"gone with no cause, {S.MONTH}"),
        C("History covered", "num", k="history covered"),
        C("Last check", "words", k="last check", cls="lc")]


LAST_ROUND = "2026-12-09 08:51:40Z"     # the census is behind: its last round ended here (relay-stale.html has the same)
BEHIND_AGE = {"wss://relay.nostr.bg": "5 h 30 min"}     # a relay in a refusal pause was last checked before that round


def behind_age(url):
    """Each relay has its fixed offset in the 30 min interval (census.md), so its last check before the last round
    (08:51:40Z) is 0 to 29 min earlier: the age at 10:42Z is 1 h 51 min plus that."""
    off = 1 if url == "wss://relay.damus.io" else 0                  # damus: 08:38:12Z on relay-stale
    off = off * 13 or sum(map(ord, url)) % 30
    m = 111 + off
    return f"{m // 60} h {m % 60} min"


def collected_table(census=True, stopped=False):
    rows = []
    for r in sorted(S.RELAY_ROWS, key=lambda r: (-r["events_30d"], r["url"])):     # sort=events_30d, then URL
        # the census is behind: health is unknown since its last round; a refusal run in force keeps its words
        health = (W.lens("relay_health", "unknown") + under(f'last check at {d(LAST_ROUND[11:])}')
                  + (health_cell(r) if r.get("refuses_since") else "") if stopped else health_cell(r))
        # a reason is the one of the last round: a time in it is at or before that round
        check = check_cell(dict(r, check=BEHIND_AGE.get(r["url"], behind_age(r["url"])),
                                reason=(r["reason"] or "").replace("10:35Z", "08:21Z") or None) if stopped else r)
        cells = [relay_cell(r["url"]), health, mega(r["events_30d"]), soh_cell(r), removals_cell(r), history_cell(r), check]
        if not census:
            cells = [cells[0]] + cells[2:6]
        rows.append(cells)
    cols = COLS if census else [COLS[0]] + COLS[2:6]
    return W.table(cols, rows, form="list", size="xl", dense=True, extra_cls="relays")


def collection_block(table, head_words="What this installation has from each relay", count=True, view_how="collection", src=None, extra=""):
    sizes = [(50, f"/relays?{QUERY}", True), (100, f"/relays?{QUERY}&limit=100", False), (500, f"/relays?{QUERY}&limit=500", False)]
    return W.block("list", head_words,
                   match_line(MATCH, f"/v1/relays?{QUERY.replace('view=collection&', '')}&format=csv", "events seen, 30 d") + table + extra
                   + W.pager(f"1–{len(S.RELAY_ROWS)} of {n(MATCH)}", f"/relays?{QUERY}&cursor={LAST_CURSOR}", sizes=sizes)
                   + columns_count(view=view_how), source=src)


def collection_src():
    return W.src(["bb.relay", "bb.relay_check_latest", "bb.seen_on_no_other"], json=f"/v1/relays?{QUERY.replace('view=collection&', '')}",
                 sql="-- collected: with [collect] relays = \"discovered\", every active relay (bb.relay has no column for it)\n"
                     "SELECT r.url, r.state, r.health, l.ms AS open_ms\nFROM bb.relay AS r\n"
                     "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                     "WHERE r.state = 'active' AND r.network IN ('clearnet', 'tor') AND r.url = r.canonical_url\nORDER BY r.url;")


COLL_JSON = f"/v1/relays?{QUERY.replace('view=collection&', '')}"
COLL_CLI = "bigbrotr relay list --state active --network clearnet,tor --sort events_30d"
COLL_CURRENT = {"state": ["active"], "network": ["clearnet", "tor"], "sort": ["events_30d"]}


def collected():
    body = (head(COLL_JSON, f"{COLL_JSON}&format=csv") + '<div class="listpage">' + presets("collection")
            + phone_filters("Collection, collected, active, clearnet and tor")
            + filter_rows("collection", "collected", current=COLL_CURRENT, directory_fields=False)
            + collection_block(collected_table(), src=collection_src()) + "</div>")
    return W.Page("relays-collection.html", "/relays?view=collection", "Relays", body, place="Relays", json=COLL_JSON,
                  cli=COLL_CLI, state="a token holder: the collection view, scope collected")


# scope known, network tor, sorted by URL: every relay of the registry, the collected ones included. With [collect]
# relays = "discovered" collect reads every active relay, so a known relay that is not collected is dormant, blocked
# or an alias: its health is unknown (health is judged only inside active, census.md) and "not collected" in place of what this
# installation saw there. url, state, health, rtt ms, software, declared, tested, last check, seen 30 d
KNOWN_ROWS = [
    ("ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion", "active", "up", 2214, "strfry 0.9.6", [11, 40, 77], [11], "6 min", 120_330),
    ("ws://3fr4i6v5gqbm4bkq2xmrw5p6x7ktvh2ws43wl5cdnfxgvxc2dpxuksad.onion", "dormant", "unknown", None, "strfry 0.9.6", [11, 77], [11], "6 h 12 min", None),
    (S.ONION, "active", "up", S.ROW[S.ONION]["rtt"], S.ROW[S.ONION]["software"], S.ROW[S.ONION]["declared"],
     S.ROW[S.ONION]["tested"], S.ROW[S.ONION]["check"], S.ROW[S.ONION]["events_30d"]),
    ("ws://jgqaglhautb4k6e6i2g34jakxiemqp6z4wynlirltuukgkft2xuglmqd.onion", "active", "up", 1842, "strfry 1.0.4", [11, 77], [11], "3 min", 88_412),
    ("ws://k3vd2oplbqzt6xk4fsmdqxj2zrw4rhtyb7cvm5ab6nqfg2keoasiwhid.onion", "blocked", "unknown", None, "unknown", [], [], "none", None),
    ("ws://nostrnetl6yd5whkldj3vqsxyyaq3tkuspy23a3qgx7cdepb4564qgqd.onion", "active", "up", 3012, "khatru 0.12", [11, 42, 77], [11, 42], "2 min", 61_904),
    ("ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion", "active", "up", 1977, "strfry 1.0.4", [11, 77], [11], "9 min", 21_402),
]
KNOWN_MATCH = 693                 # the tor relays of the registry (api.md#res-relays counts): the 89 collected and the dormant, blocked and aliases
SEEN_HEAD = C(th("Events seen,<br>30 d", "not collected: collect does not read the relay"), "num", k="events seen, 30 d")
STATE_HEAD = C("State", "val", k="state")
OPEN_HEAD = C("Open,<br>median 24 h", "num", k="open, median 24 h")
SOFT_HEAD = C(th("Software, NIPs", "the NIPs that the relay declares; in the strong weight: tested here"), "words", k="software, NIPs")


def known_cols(seen=True):
    """The columns of the list where they mean the same; Events seen says which relays collect reads."""
    return ([COLS[0]] + ([STATE_HEAD] if seen else []) + [COLS[1], OPEN_HEAD] + ([SEEN_HEAD] if seen else [])
            + [C("Last check", "words", k="last check", cls="lc"), SOFT_HEAD])


def known():
    query = KNOWN_QUERY
    rows = []
    for url, state, health, rtt, sw, dec, tes, check, seen in KNOWN_ROWS:          # sorted by URL, as the pager says
        r = {"declared": dec, "tested": tes, "software": sw}
        hw = W.lens("relay_health", health)
        rt = (q(f"{rtt / 1000:.1f}", "s") if rtt else '<span class="muted">—</span>')
        sv = n(seen) if seen is not None else W.unknown("not collected")
        ck = age(check) if check != "none" else '<span class="muted">none: a blocked relay is not checked</span>'
        soft = software_cell(r) if dec else '<span class="muted">no document</span>'
        rows.append([relay_cell(url), d(state), hw, rt, sv, ck, soft])
    assert [r[0] for r in KNOWN_ROWS] == sorted(r[0] for r in KNOWN_ROWS)
    json = f"/v1/relays?{query.replace('view=collection&', '')}"
    src = W.src(["bb.relay", "bb.relay_check_latest"], json=json,
                sql="SELECT r.url, r.state, r.health, l.ms AS open_ms\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "WHERE r.network = 'tor' AND r.url = r.canonical_url\nORDER BY r.url;")
    body = (head(json, f"{json}&format=csv") + '<div class="listpage">' + presets("collection")
            + phone_filters("Collection, known, tor")
            + filter_rows("collection", "known", current={"network": ["tor"], "sort": ["relay"]}, directory_fields=False)
            + W.block("list", "Every relay of the registry",
                      W.say(f'{n(KNOWN_MATCH)} match{SEP}sorted by URL{SEP}<a href="{W.esc(json)}&format=csv">Export CSV</a>')
                      + W.say("Known relays are every relay of the registry, the collected ones included. Collect reads "
                              "every <code>active</code> relay here; a dormant or blocked relay says <b>not collected</b> in "
                              "the place of the events seen, and its health is <code>unknown</code>: only an active relay has "
                              "a health word.")
                      + W.table(known_cols(), rows, form="list", size="wide", dense=True, extra_cls="relays")
                      + W.cap("An open time on Tor is through a circuit: it compares only with other Tor relays.")
                      + W.pager(f"1–{len(KNOWN_ROWS)} of {n(KNOWN_MATCH)}",
                                f"/relays?{query}&cursor={W.cursor([KNOWN_ROWS[-1][0]], query)}"),
                      source=src) + "</div>")
    return W.Page("relays-known.html", "/relays?scope=known", "Known relays", body, place="Relays", json=json,
                  cli="bigbrotr relay list --scope known --network tor --sort relay", state="a token holder, scope known")


MONITOR_QUERY = "scope=known&state=active&sort=relay"


def monitor_only():
    """Collect is off (web.md#relay-list, #states): scope collected holds no relay, so the list opens on scope known
    and says "checked by the census" in place of "collected"."""
    rows = []
    for r in sorted(S.RELAY_ROWS, key=lambda r: r["url"]):
        rows.append([relay_cell(r["url"]), health_cell(r), open_cell(r), check_cell(r), software_cell(r)])
    json = f"/v1/relays?{MONITOR_QUERY}"
    filt = W.filters([("scope", [("collected", "/relays?scope=collected", False, 0),
                                 ("known", "/relays?scope=known", True, S.KNOWN)]),
                      ("state", [("all", "/relays?scope=known", False, None), ("active", f"/relays?{MONITOR_QUERY}", True, None),
                                 ("dormant", "/relays?scope=known&state=dormant", False, None)])])
    src = W.src(["bb.relay", "bb.relay_check_latest"], json=json,
                sql="SELECT r.url, r.health, l.ms AS open_ms\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "WHERE r.state = 'active' AND r.url = r.canonical_url\nORDER BY r.url;")
    active = S.HEALTH["up"] + S.HEALTH["down"]
    body = (head(json, f"{json}&format=csv", monitor=True) + filt
            + W.notice("note", "Not collected: this installation runs only the census",
                       "<code>collection.roles</code> is <code>[\"census\"]</code> in <code>/v1/meta</code>: collect reads "
                       "no relay, so scope <code>collected</code> holds none. The list opens on scope <code>known</code>: "
                       "every relay of the registry, checked by the census.",
                       ways=W.MONITOR_WAYS)
            + W.block("list", "Relays checked by the census",
                      W.say(f'{n(active)} match{SEP}sorted by URL{SEP}<a href="{W.esc(json)}&format=csv">Export CSV</a>')
                      + W.table(known_cols(seen=False), rows, form="list", size="wide", dense=True, extra_cls="relays")
                      + W.cap("What collect would see on a relay (events seen, on no other relay, gone with no cause, "
                              "history) is not collected here.")
                      + W.pager(f"1–{len(rows)} of {n(active)}",
                                f"/relays?{MONITOR_QUERY}&cursor={W.cursor([max(r['url'] for r in S.RELAY_ROWS)], MONITOR_QUERY)}"),
                      source=src))
    return W.Page("relays-monitor-only.html", "/relays", "Relays", body, place="Relays", json=json,
                  cli="bigbrotr relay list --scope known --state active --sort relay", disabled=W.MONITOR_OFF,
                  state="monitor only: scope collected is empty, the list opens on scope known")


def census_off():
    src = W.src(["bb.relay", "bb.seen_on_no_other"], json=COLL_JSON,
                sql="SELECT url, state, network\nFROM bb.relay\nWHERE state = 'active' AND network IN ('clearnet', 'tor') AND url = canonical_url\nORDER BY url;")
    note = W.notice("note", "Health, open time, checks, software and NIPs: not measured by this installation",
                    CENSUS_OFF + " No NIP-11 document is fetched. The "
                    "collection data stay: what this installation saw on each relay, and its history sessions.",
                    ways=CENSUS_WAYS)
    body = (head(COLL_JSON, f"{COLL_JSON}&format=csv") + note + '<div class="listpage">'
            + phone_filters("Collection, collected, active, clearnet and tor")
            + filter_rows("collection", "collected", census=False, current=COLL_CURRENT)
            + collection_block(collected_table(census=False), src=src,
                               view_how="collection") + "</div>")
    return W.Page("relays-census-off.html", "/relays", "Relays", body, place="Relays", json=COLL_JSON,
                  cli=COLL_CLI, state="the census is off")


def census_stopped():
    src = W.src(["bb.relay", "bb.relay_check_latest"], json=COLL_JSON,
                sql="SELECT r.url, r.health, l.at\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "WHERE r.state = 'active' AND r.network IN ('clearnet', 'tor') AND r.url = r.canonical_url\nORDER BY r.url;")
    note = W.notice("warn", "The census is behind: health unknown",
                    f"The last census checks ran at {W.at(LAST_ROUND)}, {q(1, 'h')} {q(51, 'min')} ago: more than 3 × the check "
                    f"interval ({q(1, 'h')} {q(30, 'min')}). A health word that old is not shown as current: it reads "
                    "<code>unknown</code> with a grey lens until a new check runs. Collection goes on: the events seen and "
                    "the history are current.",
                    ways=["bigbrotr status census", "docker compose ps census"])
    body = (head(COLL_JSON, f"{COLL_JSON}&format=csv") + note + '<div class="listpage">' + presets("collection")
            + phone_filters("Collection, collected, active, clearnet and tor")
            + filter_rows("collection", "collected", current=COLL_CURRENT, directory_fields=False)
            + collection_block(collected_table(stopped=True), src=src) + "</div>")
    return W.Page("relays-census-behind.html", "/relays", "Relays", body, place="Relays", json=COLL_JSON,
                  cli=COLL_CLI, state="the census is behind: health unknown")


def pages():
    return [directory(), directory_before_reach(), collected(), known(), census_off(), census_stopped(), monitor_only()]
