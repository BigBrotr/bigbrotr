"""The relay list (`/relays`): the relays this installation collects from, and the relays it knows (web.md#relay-list).

Files: relays.html (scope collected), relays-known.html (scope known), relays-census-off.html (the census is off:
health and checks are not measured by this installation).
"""
import sample as S
import web as W
from routes import coverage as COV
from web import C, SEP, a, d, n, q

QUERY = "scope=collected&state=active&network=clearnet,tor&sort=events_30d"
KNOWN_QUERY = "scope=known&health=up&network=tor&nip=77"
SORT_UNEXPLAINED = "/relays?scope=collected&state=active&network=clearnet,tor&sort=unexplained_share"
MATCH = S.COLLECTED - 5                     # the active collected relays on clearnet and Tor: not the 4 i2p and 1 loki


def relay_cell(url):
    """The address of a relay in the first column: an onion host may break anywhere, a short host never."""
    out = W.relay(url)
    return out.replace('class="h"', 'class="h any"') if len(url.split("://")[1]) > 36 else out


def nips(r):
    """The NIP-11 declaration, and in brackets what this installation saw work."""
    return f'{d(" ".join(map(str, r["declared"])))} ({d(" ".join(map(str, r["tested"])))})'


def health_cell(r, census=True):
    """The health word from the census, or the refusal words in its place (census.md#refusals)."""
    if r.get("refuses_since"):
        return W.unknown(f'refuses this installation since {W.day(r["refuses_since"])}')
    word = W.lens("relay_health", r["health"])
    if r["health"] == "down":
        word = f'<span title="unreachable from this installation">{word}</span>'
    return word


def rtt_cell(r):
    if r["rtt"] is None:
        return '<span class="muted" title="no ok open check in 24 h">—</span>'
    v = q(f'{r["rtt"] / 1000:.1f}', "s") if r["rtt"] >= 1000 else q(r["rtt"], "ms")
    return v + (f' <span class="muted" title="the time to the edge of {W.esc(r["cdn"])}, not to the relay">edge</span>' if r["cdn"] else "")


def soh_cell(r):
    events, share, (yes, no, unk) = r["soh"]
    tip = f"{events:,} events: author declares the relay {yes:,} · does not {no:,} · unknown {unk:,}"
    return (f'<span title="{tip}">{W.pct(share)}</span> '
            f'<span class="muted">({n(S.RELAYS_COVERED)})</span>')


def small_pct(ratio):
    """A small share with two significant digits, so a share above zero never reads as zero."""
    if ratio == 0:
        return q("0", "%")
    v = ratio * 100
    places = max(1, 1 - int(f"{v:e}".split("e")[1]))
    return q(f"{v:.{places}f}", "%")


def removals_cell(r):
    """The unexplained share of the ids audited, with its denominator; the count in the title (web.md#relay-list)."""
    if r["removals"] is None:
        return W.unknown("not audited")
    unexplained, audited = r["removals"]
    return (f'<span title="{unexplained:,} unexplained of {audited:,} ids audited">{small_pct(unexplained / audited)}</span> '
            f'<br><span class="muted">of {W.big(audited)} ids</span>')


def history_cell(r):
    frm, ratio, last = r["history"]
    if (r["url"], "req") in COV.BANDS:          # the same numbers as the coverage page
        frm, ratio = COV.history_of(r["url"])
    out = f'{W.pct(ratio, 0)} from {W.day(frm)}'
    if last != "ok":
        out += f'{SEP}last {W.lens("session_status", last)}'
    return out


def age(s):
    """A relative time, "2 min": the digits mono, the unit in the text face."""
    v, unit = s.split(" ")
    return q(v, unit)


def check_cell(r):
    out = age(r["check"])
    if r.get("paused_until"):
        out += f'{SEP}paused (rate limit) until {d(r["paused_until"])}'
    elif r.get("reason"):
        rs = W.esc(r["reason"])
        out += SEP + (f'<span class="nowrap">{rs}</span>' if len(rs) <= 12 else rs)
    return out


def head(scope, total_line=True):
    known_link = a("/relays?scope=known", f'{n(S.KNOWN)} known')
    coll_link = a("/relays", f'{n(S.COLLECTED)} collected')
    big = (f'{n(S.COLLECTED)} collected on {n(S.ADDRESSES)} addresses (+{n(S.ADDRESSES_CDN)} CDN){SEP}{known_link}' if scope == "collected"
           else f'{n(S.KNOWN)} known on {n(S.KNOWN_ADDRESSES)} addresses (+{n(S.KNOWN_ADDRESSES_CDN)} CDN){SEP}{coll_link}')
    return W.title("Relays", json=f"/v1/relays?{QUERY}" if scope == "collected" else f"/v1/relays?{KNOWN_QUERY}",
                   sub=[big, "open and read checks every 30 min, from this installation"])


def filter_rows(scope, census=True, current=None):
    cur = current or {}

    def opts(name, values, labels=None):
        out = [] if cur.get(name) else [("all", f"/relays?scope={scope}", True, None)]
        for v in values:
            sel = v in cur.get(name, [])
            out.append((W.esc((labels or {}).get(v, v)), f"/relays?{name}={v}" if name != "scope" else ("/relays" if v == "collected" else "/relays?scope=known"), sel, None))
        return out
    rows = [("scope", [("collected", "/relays", scope == "collected", S.COLLECTED), ("known", "/relays?scope=known", scope == "known", S.KNOWN)]),
            ("state", opts("state", ["active", "dormant", "alias", "blocked"])),
            ("network", opts("network", ["clearnet", "tor", "i2p", "loki"]))]
    if census:
        rows.append(("health", opts("health", ["up", "flaky", "down", "unknown"])))
        rows.append(("NIP", opts("nip", ["77", "42", "50", "45"], {"77": "NIP-77 tested", "42": "NIP-42 tested", "50": "NIP-50 declared", "45": "NIP-45 declared"})))
        rows.append(("requires", opts("requires", ["auth", "payment"])))
    return W.filters(rows)


def counts_line():
    return W.say(f'paused (rate limit) {n(S.PAUSED)}{SEP}refuse this installation {n(S.REFUSING)}{SEP}'
                 f'{n(S.CANDIDATES)} candidates{SEP}{a("/relays?state=alias", f"{n(S.ALIASES)} aliases")}. '
                 "Candidates are not in the list: the census has not validated them yet.")


def match_line(match, csv):
    return W.say(f'{n(match)} match{SEP}<a href="{W.esc(csv)}">Export CSV</a>')


def th(words, tip):
    return f'<span title="{tip}">{words}</span>'


COLS = [C("Relay", "key"),
        C(th("Health", "from this installation: up when the last round answered; flaky after 1 failed round; "
                       "down after 3 failed rounds in a row"), "words", k="health", r=True, cls="hc"),
        C("RTT p50<br>24 h", "num", k="RTT p50 24 h"),
        C(th("Seen 30 d", "seen by this installation"), "num", k="seen 30 d"), C("Seen only here<br>(of covering)", "val", k="seen only here"),
        C(a(SORT_UNEXPLAINED, th(f"Unexplained<br>{S.MONTH}", "copies the relay stopped serving with no removal cause, "
                                                                "as a share of the ids audited; sorts by that share")),
          "num", k="unexplained"), C("History", "words", k="history"),
        C("Last check", "words", k="last check", cls="lc"), C("Software, NIPs declared (tested)", "words", k="software")]


def collected_table(census=True):
    rows = []
    for r in S.RELAY_ROWS:
        cells = [relay_cell(r["url"]), health_cell(r), rtt_cell(r), n(r["events_30d"]), soh_cell(r), removals_cell(r),
                 history_cell(r), check_cell(r), f'{d(W.esc(r["software"]))}{SEP}{nips(r)}']
        if not census:
            cells = [cells[0]] + cells[3:7]
        rows.append(cells)
    cols = COLS if census else [COLS[0]] + COLS[3:7]
    return W.table(cols, rows, form="list", size="xl", dense=True, extra_cls="relays")


def heads_note():
    return W.cap("Seen 30 d: the events of the last 30 days that this installation saw on the relay; it depends on what it "
                 f"could read there. Seen only here: the share of the relay's events of {d(S.MONTH)} that no other collected "
                 f"relay had, restricted kinds left out; in brackets the relays that covered {d(S.MONTH)}. Unexplained: the copies "
                 f"of {d(S.MONTH)} that the relay stopped serving with no removal cause, as a share of the ids the audit compared there. "
                 "Health is the word the census wrote, from this installation; latency never enters it, and the RTT compares "
                 "only inside one network.")


def collected():
    src = W.src(["bb.relay", "bb.relay_check_latest"], json=f"/v1/relays?{QUERY}",
                sql="SELECT r.url, r.state, r.health, l.ms AS open_ms\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "WHERE r.state = 'active' AND r.url = r.canonical_url\nORDER BY r.url;")
    body = (head("collected")
            + filter_rows("collected", current={"state": ["active"], "network": ["clearnet", "tor"]})
            + counts_line()
            + W.block("list", "Collected relays",
                      match_line(MATCH, f"/v1/relays?{QUERY}&format=csv") + collected_table() + heads_note()
                      + W.pager(f"1–{len(S.RELAY_ROWS)} of {n(MATCH)}{SEP}sorted by seen 30 d, then URL",
                                f"/relays?{QUERY}&cursor=eyJrIjpbIndzczovL25vc3RyLm94dHIuZGV2Il19"),
                      aside="each word from this installation", source=src))
    return W.Page("relays.html", "/relays", "Relays", body, place="Relays", json=f"/v1/relays?{QUERY}",
                  cli="bigbrotr relay list --state active --network clearnet,tor --sort events_30d", state="a token holder, scope collected")


KNOWN_ROWS = [
    ("ws://mlzqqphwzxizjbdkbw7dx2ow6i7vtavokvjtsfxdlqrlpjaqte63hyzr.onion", "up", 2610, "nostr-rs-relay 0.9.0", [1, 11, 42, 77], [11, 77], "1 min"),
    ("ws://jgqaglhautb4k6e6i2g34jakxiemqp6z4wynlirltuukgkft2xuglmqd.onion", "up", 1842, "strfry 1.0.4", [11, 77], [11, 77], "3 min"),
    ("ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion", "up", 2214, "strfry 0.9.6", [11, 40, 77], [11, 77], "6 min"),
    ("ws://nostrnetl6yd5whkldj3vqsxyyaq3tkuspy23a3qgx7cdepb4564qgqd.onion", "up", 3012, "khatru 0.12", [11, 42, 77], [11, 42, 77], "2 min"),
    ("ws://oxtrdevav64z64yb7x6rjg4ntzqjhedm5b5zjqulugknhzr46ny2qbad.onion", "up", 1977, "strfry 1.0.4", [11, 77], [11, 77], "9 min"),
]


def known():
    query = KNOWN_QUERY
    rows = []
    for url, health, rtt, sw, dec, tes, check in KNOWN_ROWS:
        r = {"declared": dec, "tested": tes}
        rows.append([relay_cell(url), W.lens("relay_health", health), q(f"{rtt / 1000:.1f}", "s"), d(sw), nips(r), age(check)])
    cols = [C("Relay", "key"), C("Health", "state", r=True), C("RTT p50 24 h", "num", k="RTT p50 24 h"), C("Software", "val"),
            C("NIPs declared (tested)", "words", k="NIPs"), C("Last check", "val", k="last check")]
    src = W.src(["bb.relay", "bb.relay_check_latest"], json=f"/v1/relays?{query}",
                sql="SELECT r.url, r.health, l.ms AS open_ms\nFROM bb.relay AS r\n"
                    "LEFT JOIN bb.relay_check_latest AS l ON l.relay_url = r.canonical_url AND l.type = 'open'\n"
                    "WHERE r.network = 'tor' AND r.health = 'up' AND r.url = r.canonical_url\nORDER BY r.url;")
    body = (head("known")
            + filter_rows("known", current={"health": ["up"], "network": ["tor"], "nip": ["77"]})
            + counts_line()
            + W.block("list", "Known relays",
                      match_line(41, f"/v1/relays?{query}&format=csv")
                      + W.say("Known relays are discovered and validated, and this installation does not collect from them: "
                              "seen 30 d, seen only here, unexplained and history are <b>not collected</b>, so they have no "
                              "column here. The census checks them as it checks the collected relays.")
                      + W.table(cols, rows, form="list", size="wide", dense=True, extra_cls="relays")
                      + W.cap("RTT on Tor is through a circuit: it compares only with other Tor relays.")
                      + W.pager(f"1–{len(KNOWN_ROWS)} of {n(41)}{SEP}sorted by URL",
                                f"/relays?{query}&cursor=eyJrIjpbIndzOi8vb3h0cmRldmF2NjR6NjR5Yjd4NnJqZzRudHpxamhlZG01YjV6anF1bHVna25oenI0Nm55MnFiYWQub25pb24iXX0"),
                      aside="each word from this installation", source=src))
    return W.Page("relays-known.html", "/relays?scope=known", "Known relays", body, place="Relays", json=f"/v1/relays?{query}",
                  cli="bigbrotr relay list --scope known --health up --network tor --nip 77", state="a token holder, scope known")


def census_off():
    src = W.src(["bb.relay"], json=f"/v1/relays?{QUERY}",
                sql="SELECT url, state, network\nFROM bb.relay\nWHERE state = 'active'\nORDER BY url;")
    note = W.notice("note", "Health, RTT, checks, software and NIPs: not measured by this installation",
                    "The census is off (<code>surfaces.census</code> is <code>\"off\"</code> in <code>/v1/meta</code>), so no relay is checked from here and no "
                    "NIP-11 document is fetched. The "
                    "collection data stay: what this installation saw on each relay, and its history sessions.",
                    ways=["bigbrotr config check", "bigbrotr census status"])
    body = (W.title("Relays", json=f"/v1/relays?{QUERY}",
                    sub=[f'{n(S.COLLECTED)} collected on {n(S.ADDRESSES)} addresses (+{n(S.ADDRESSES_CDN)} CDN){SEP}'
                         f'{a("/relays?scope=known", f"{n(S.KNOWN)} known")}', "no checks: the census is off"])
            + note
            + filter_rows("collected", census=False, current={"state": ["active"], "network": ["clearnet", "tor"]})
            + W.block("list", "Collected relays",
                      match_line(MATCH, f"/v1/relays?{QUERY}&format=csv") + collected_table(census=False)
                      + W.pager(f"1–{len(S.RELAY_ROWS)} of {n(MATCH)}{SEP}sorted by seen 30 d, then URL",
                                f"/relays?{QUERY}&cursor=eyJrIjpbIndzczovL25vc3RyLm94dHIuZGV2Il19"),
                      source=src))
    return W.Page("relays-census-off.html", "/relays", "Relays", body, place="Relays", json=f"/v1/relays?{QUERY}",
                  cli="bigbrotr relay list --state active --network clearnet,tor", state="the census is off")


def pages():
    return [collected(), known(), census_off()]
