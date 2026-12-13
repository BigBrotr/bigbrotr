"""Author page (`/authors/{pubkey}`): for one pubkey, the current profile, what it published and where
(web.md#author, api.md#res-author). The blocks of v0.10 (rank and counts, follows gained and lost) are drawn
with the later routes.

Files: author.html (a token holder), author-gift-wrap.html (a key whose every event is a kind 1059 gift wrap,
with no profile), author-not-found.html (404 not-found).
"""
import random
from datetime import datetime, timezone

import sample as S
import web as W
from routes import event as EV
from routes import events as E
from routes.event import avatar, break_ways, nothing, npub1
from web import C, SEP, a, d, n, q

UTC = timezone.utc
PATH = f"/authors/{S.NPUB}"
JSON = f"/v1/authors/{S.NPUB}"


def full(npub):
    """An npub on its own page: in full, in two halves that break only at the middle."""
    return f'<span class="id64"><span class="d">{npub[:32]}</span><span class="d">{npub[32:]}</span></span>'


def when(ts, time=True):
    dt = datetime.fromtimestamp(ts, UTC)
    return W.at(dt.strftime("%Y-%m-%d %H:%M:%SZ")) if time else W.day(dt.strftime("%Y-%m-%d"))


# kinds of the author (author_kind): kind, name, events, level. They add up to events.total.
KINDS = [(1, "text note", 1202, "full"), (7, "reaction", 590, "lean"), (6, "repost", 16, "full"),
         (30023, "long-form content", 12, "full"), (3, "follow list", 9, "full"), (10002, "relay list", 6, "full"),
         (0, "profile", 4, "full"), (5, "deletion request", 1, "full")]
TOTAL = 1840
assert sum(k[2] for k in KINDS) == TOTAL

# the outbox check: the relays of the current kind 10002, each with seen_90d of expected_90d, or the reason
OUTBOX = [("wss://inbox.example.org", "read", None, None, "not_declared_for_writes"),
          ("wss://nos.lol", "", 48, 61, None),
          ("wss://nostr.example.org", "", 31, 58, None),
          ("wss://paid.example.net", "write", 0, 0, "not_covered"),
          ("wss://relay.damus.io", "", 59, 61, None),
          ("wss://relay.primal.net", "write", 61, 61, None)]
REASON_WORDS = {
    "not_declared_for_writes": "a read relay: the author does not write there",
    "not_covered": "not covered: no covered window holds the author’s events; the relay refuses history to this installation",
    "not_collected": "not collected", "below_retention": "every expected event is below the relay’s retention horizon",
    "no_events": "the author published nothing there in 90 days",
}
# found_on: relays not declared that hold 90 % or more of the author's events, listed only with declared_share >= 0.5
FOUND = [("wss://nostr.wine", 1693, 0.58, True), ("wss://relay.nostr.band", 1702, 0.31, False)]


def months():
    """months[] of the document, 2023-01 to 2026-12 (the month so far): they add up to events.total."""
    rnd = random.Random(7)
    out = [f"{y}-{m:02d}" for y in (2023, 2024, 2025, 2026) for m in range(1, 13)]
    vals = [int(24 + 12 * rnd.random() + (i / len(out)) * 18) for i, _ in enumerate(out)]
    vals[-2], vals[-1] = 66, 14       # 2026-11 holds 66 events; 2026-12 to the 8th, 14
    rest = TOTAL - sum(vals)          # spread the difference over the older months, so the sum is exact
    for i in range(len(vals) - 2):
        vals[i] += rest // (len(vals) - 2) + (1 if i < rest % (len(vals) - 2) else 0)
    assert sum(vals) == TOTAL
    return out, vals


MONTHS, MVALS = months()
CHARTS = {
    "author-months": {"form": "months", "src": ["bb.events_of(author, kinds)"], "api": "author-months", "asof": S.AS_OF,
                      "data": {"months": MONTHS, "values": MVALS, "what": "Events of the author per created_at month",
                               "partial_last": "2026-12 so far: to the last created_at, 2026-12-08",
                               "above": "events", "below": "`created_at` month (UTC)", "height": 96}},
}
API = {
    "author-months": (JSON, f"SELECT toStartOfMonth(toDateTime(created_at)) AS month, count() AS events\n"
                            f"FROM bb.events_of(author = '{S.PUBKEY}', kinds = [])\nGROUP BY month\nORDER BY month;"),
}


def header():
    about = ("Relays, graphs and the numbers behind them. I count what the relays serve, not what they promise.")
    body = (f'<div class="profile">{avatar(S.PUBKEY, 48)}<div>'
            f'<p class="p-name">{W.esc(S.NAME)}</p>'
            f'<p class="p-nip05"><span class="d">{W.esc(S.NIP05)}</span> <span class="muted">NIP-05 as written, not checked</span></p>'
            f'<p class="p-about">{W.esc(about)}</p></div></div>'
            + W.cap(f"Profile: the kind {d(0)} of {when(1795012003)}, the current one of {n(4)} versions stored here."))
    return W.block("profile", "Profile", body, aside=f"kind {d(0)}{SEP}event {E.short_link(E.hid('profile-v4'))}",
                   span=7, source=W.src(["bb.current_profile"], json=JSON,
                                        sql=f"SELECT created_at, id, content\nFROM bb.current_profile\nWHERE pubkey = '{S.PUBKEY}';"))


def numbers():
    return W.block(
        "numbers", "Numbers",
        W.figs([("Events stored", n(TOTAL), f"{n(len(KINDS))} kinds"),
                ("Follows", n(412), f"current kind {d(3)}")], "The author in numbers")
        + W.facts([("first <code>created_at</code>", when(1672531201)), ("last <code>created_at</code>", when(1796724012))]),
        span=5,
        source=W.src(["bb.author_kind", "bb.follows"], json=JSON,
                     sql=f"SELECT kind, sum(n) AS events\nFROM bb.author_kind\nWHERE pubkey = '{S.PUBKEY}'\nGROUP BY kind;"))


LEVEL_WORDS = {"full": "every field is stored", "lean": "counts are exact, content is not kept",
               "meta": "counts are exact; content, tags and signature are not kept"}


def kinds_block():
    rows = [[a(f"/events?authors={S.NPUB}&kinds={k}", d(k)), nm, n(c), d(lv), LEVEL_WORDS[lv]] for k, nm, c, lv in KINDS]
    return W.block("kinds", "Events by kind",
                   W.table([C("Kind", "key"), C("Name", "words"), C("Events", "num", r=True, k="events"), C("Level", "val"),
                            C("What is kept", "words", k="kept")], rows, size="mid"),
                   aside=f"{n(TOTAL)} events",
                   source=W.src(["bb.author_kind"], json=JSON,
                                sql=f"SELECT kind, sum(n) AS events\nFROM bb.author_kind\nWHERE pubkey = '{S.PUBKEY}'\n"
                                    "GROUP BY kind\nORDER BY events DESC;"))


def outbox_block():
    rows = []
    for url, marker, seen, exp, reason in OUTBOX:
        mk = d(marker) if marker else '<span class="words">none</span>'
        if reason is None:
            share = W.pct(seen / exp, 1)
            val = f"{share} <span class=\"muted\">{n(seen)} of {n(exp)}</span>"
            words = ""
        else:
            # a read relay has no share to measure: "–"; the other reasons leave a share that is not known
            val = '<span class="na">–</span>' if reason in ("not_declared_for_writes", "no_events") else W.unknown("no share")
            words = REASON_WORDS[reason][0].upper() + REASON_WORDS[reason][1:]
        rows.append([W.relay(url), mk, val, words])
    found = "".join(f"<li>{W.relay(u)}{SEP}{n(ev)} of {n(TOTAL)} events ({W.pct(ev / TOTAL, 1)}){SEP}"
                    f"{W.pct(ds, 1)} of the events it holds come from authors who declare it{SEP}provenance recorded for {d(9)} of {d(11)} months</li>"
                    for u, ev, ds, listed in FOUND if listed)
    return W.block(
        "outbox", "Outbox check",
        W.say(f"For each relay of the current kind {d(10002)}: the author’s events of the last {q(90, 'days')} that the "
              "relay was expected to hold (declared at their <code>created_at</code>, inside its covered windows, above its "
              "retention horizon), and how many of them it was seen holding.")
        + W.table([C("Relay", "key"), C("Marker", "val", r=True, k="marker"), C("Seen, 90 d", "num", k="seen, 90 d"),
                   C("What it says", "words", k="")], rows, size="wide")
        + "<h3 class=\"minor\">Not declared, holds 90 % or more</h3>"
        + f'<ul class="found">{found}</ul>'
        + W.cap("A relay that holds most of the author’s events is listed only when most of its events come from "
                "authors who declare it: an aggregator or an inbox relay holds them because other clients send them there."),
        aside=f"last {q(90, 'days')}{SEP}to {W.day(S.COMPLETE_TO)}",
        source=W.src(["bb.current_relay_list", "bb.write_relay_span", "bb.coverage", "bb.retention", "bb.author_relay"],
                     json=JSON, sql=f"-- the outbox check in SQL (API reference, the author resource), with\n"
                                    f"-- P = '{S.PUBKEY}'\n-- now = the end of insert day {S.COMPLETE_TO}"))


def activity_block():
    return W.block("activity", "Activity", W.chart("author-months"),
                   aside=f"events per <code>created_at</code> month{SEP}{W.day('2023-01')} to {W.day('2026-12')}, so far", span=12)


def latest_block():
    # the author's five newest events of every kind: all of December (web.md#author, kinds = [])
    rows = [E.ROWS[0],
            (E.hid("reaction-1207"), 1796670131, 7, "", "lean"),
            (E.hid("relay-list-1205"), 1796459400, 10002, "", "full"),
            (EV.KIND5, 1796379160, 5, "", "full"),
            E.ROWS[1]]
    return W.block("latest", "Latest events",
                   E.events_table(rows, with_author=False)
                   + f'<p class="more">{a(f"/events?authors={S.NPUB}", f"All {n(TOTAL)} events of this author")}</p>',
                   aside="newest first",
                   source=W.src(["bb.events_of(author, kinds)"], json=f"/v1/events?authors={S.NPUB}",
                                sql=f"SELECT id, kind, created_at, level, content\nFROM bb.events_of(author = '{S.PUBKEY}', kinds = [])\n"
                                    "ORDER BY created_at DESC, id ASC\nLIMIT 5;"))


def author_page():
    body = (W.title("Author", full(S.NPUB), json=JSON,       # the title is the id; the name a stranger typed is in the facts
                    sub=[f'name <span class="d">{W.esc(S.NAME)}</span>', f"pubkey {W.short(S.PUBKEY)}", f"{n(TOTAL)} events stored"])
            + "\n" + W.grid(header(), numbers())
            + "\n" + W.grid(kinds_block())
            + "\n" + W.grid(outbox_block())
            + "\n" + W.grid(activity_block())
            + "\n" + W.grid(latest_block()))
    return W.Page("author.html", PATH, f"Author {S.NAME}", body, json=JSON, cli=f"bigbrotr author {S.NPUB}",
                  state="a token holder: an author with a profile, a relay list and follows")


# ---------------------------------------------------------------- a gift-wrap key
GW_PUB = E.hid("gift-wrap-key")
GW_NPUB = npub1(GW_PUB)


GW_KINDS_SQL = f"SELECT kind, sum(n) AS events\nFROM bb.author_kind\nWHERE pubkey = '{GW_PUB}'\nGROUP BY kind;"


def gift_wrap_page():
    body = (W.title("Author", full(GW_NPUB), json=f"/v1/authors/{GW_NPUB}",
                    sub=[f"pubkey {W.short(GW_PUB)}", f"{n(3)} events stored"])
            + "\n" + W.notice("note", f"Every event of this key is a kind {d(1059)} gift wrap: it is in no author statistic",
                              "Each gift wrap is signed by a fresh random key, so such a key is not a person. Its events are "
                              "kept; the active authors, the follows and the outbox check leave it out.")
            + "\n" + W.grid(
                W.block("profile", "Profile", W.say(nothing("no profile stored") + f": no kind {d(0)} of this key is "
                                                    "stored here."), span=7,
                        source=W.src(["bb.current_profile"], json=f"/v1/authors/{GW_NPUB}",
                                     sql=f"SELECT created_at, id, content\nFROM bb.current_profile\nWHERE pubkey = '{GW_PUB}';")),
                W.block("numbers", "Numbers",
                        W.figs([("Events stored", n(3), f"kind {d(1059)}"), ("Kinds", n(1), "gift wrap only")],
                               "The key in numbers")
                        + W.facts([("first <code>created_at</code>", when(1795310402)), ("last <code>created_at</code>", when(1796640988))]),
                        span=5,
                        source=W.src(["bb.author_kind"], json=f"/v1/authors/{GW_NPUB}", sql=GW_KINDS_SQL)))
            + "\n" + W.grid(W.block("kinds", "Events by kind",
                        W.table([C("Kind", "key"), C("Name", "words"), C("Events", "num", r=True, k="events"), C("Level", "val"),
                                 C("What is kept", "words", k="kept")],
                                [[a(f"/events?authors={GW_NPUB}&kinds=1059", d(1059)), "gift wrap", n(3), d("lean"), LEVEL_WORDS["lean"]]], size="mid")
                        + W.say(f"Level <code>lean</code> by the rule <code>encrypted = \"lean\"</code>."),
                        span=12, source=W.src(["bb.author_kind"], json=f"/v1/authors/{GW_NPUB}", sql=GW_KINDS_SQL)))
            + "\n" + W.grid(W.block("rest", "Follows and relay list",
                                    W.say(nothing("none stored") + f": no kind {d(3)} and no kind {d(10002)} of this key, so "
                                          "there is no follow count and no outbox check."),
                                    source=W.src(["bb.current_follows", "bb.current_relay_list"], json=f"/v1/authors/{GW_NPUB}",
                                                 sql=f"SELECT count() FROM bb.current_follows WHERE pubkey = '{GW_PUB}';\n"
                                                     f"SELECT count() FROM bb.current_relay_list WHERE pubkey = '{GW_PUB}';")))
            + "\n" + W.grid(W.block("latest", "Latest events",
                        E.events_table([(E.hid(f"gw{i}"), ts, 1059, "", "lean") for i, ts in
                                        enumerate((1796640988, 1795902117, 1795310402))], with_author=False),
                        aside="newest first", span=12,
                        source=W.src(["bb.events_of(author, kinds)"], json=f"/v1/events?authors={GW_NPUB}",
                                     sql=f"SELECT id, created_at, kind\nFROM bb.events_of(author = '{GW_PUB}', kinds = [])\n"
                                         "ORDER BY created_at DESC, id\nLIMIT 10;"))))
    return W.Page("author-gift-wrap.html", f"/authors/{GW_NPUB}", "Author: gift-wrap key", body,
                  json=f"/v1/authors/{GW_NPUB}", cli=f"bigbrotr author {GW_NPUB}",
                  state="a gift-wrap key: every event is a kind 1059 gift wrap, no profile")


def not_found_page():
    npub = npub1(E.hid("missing-author"))
    body = (W.title("Author", full(npub), json=f"/v1/authors/{npub}")
            + "\n" + break_ways(W.notice("note", nothing("No author with this key in the record"),
                              "No event of this key is stored in this installation, and the index is complete. The key may "
                              "publish on relays that this installation does not collect.",
                              ways=[f"bigbrotr author {npub}", "bigbrotr relay list"]), npub)
            + "\n" + W.ubox(npub)
            + "\n" + W.cap(f"HTTP {d(404)} <code>not-found</code>{SEP}{a('/relays', 'Relays collected here')}"))
    return W.Page("author-not-found.html", f"/authors/{npub}", "Author not found", body, json=f"/v1/authors/{npub}",
                  status=404, state="404 not-found: no stored event of this key")


def index_incomplete_page():
    npub = npub1(E.hid("indexing-author"))
    body = (W.title("Author", full(npub), json=f"/v1/authors/{npub}")
            + "\n" + break_ways(W.notice("warn", f"Not found yet: the index is incomplete for insert day {W.day('2026-12-08')} ({q(73, '%')})",
                              "The author may have stored events. The author index of that day is being rebuilt, and a key is "
                              "found only when its day is complete. \u201cNot found\u201d would be wrong now.",
                              f"Try again in {q(30, 's')} (the answer carries <code>Retry-After: 30</code>), or follow the "
                              f"rebuild on the {a('/status', 'status page')}: its derived line reads “1 insert day marked: "
                              f"{d('2026-12-08')}, {q(73, '%')}”.",
                              ways=[f"bigbrotr author {npub}", "bigbrotr status"]), npub)
            + "\n" + W.cap(f"HTTP {d(503)} <code>index-incomplete</code>{SEP}{a('/status', 'status page')}"))
    return W.Page("author-index-incomplete.html", f"/authors/{npub}", "Author: not found yet", body,
                  json=f"/v1/authors/{npub}", status=503, as_of=W.at("2026-12-09 10:44:05Z"),
                  state="503 index-incomplete: the author index of an insert day is being rebuilt")


def pages():
    return [author_page(), gift_wrap_page(), not_found_page(), index_incomplete_page()]
