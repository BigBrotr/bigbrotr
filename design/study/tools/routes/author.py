"""Author page (`/authors/{pubkey}`): for one pubkey, the three questions of an author about their own key: where
are my events and since when, are my deletions followed, what is kept of me (web.md#author, api.md#res-author). The
page answers first, in lines under the title, then gives the detail. Anyone may read it, so it never says "your
events".

The order: title and facts; the lines of answer; Declared relays (the outbox check of 90 days); Where the events are;
Relays per event, 90 days; Events by kind; What is kept of this key; Activity; Latest events; Profile. The line and
the block of the deletion requests arrive with the data of v0.8 (routes/author_v08.py), the rank, the counts and the
follows with v0.10 (routes/graph.py): both draw this page with their parts.

The withheld kinds (web.md#withheld). An anonymous reader gets no count of them per author: "Events by kind" names
each withheld kind of the key with the words "listed for the operator only", with no count and no link; the events
seen, the months and the lines of answer leave these kinds out and say so; "Latest events" holds none of them. A token
holder sees all.

Files: author.html (an anonymous reader, public mode), author-operator.html (a token holder: the withheld kinds are
counted, linked and listed), author-no-relay-list.html (no kind 10002 of the key is stored), author-gift-wrap.html (a
token holder: a key whose every event is a kind 1059 gift wrap), author-not-found.html (404 not-found),
author-index-incomplete.html (503 index-incomplete).
"""
import random
import re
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
NPUB_SHORT = f"{S.NPUB[:9]}…{S.NPUB[-5:]}"            # npub1wj67…gemf6: the cut of a title and of a share text
ABOUT = "Relays, graphs and the numbers behind them. I count what the relays serve, not what they promise."


def full(npub):
    """An npub on its own page: in full, in two halves that break only at the middle."""
    return f'<span class="id64"><span class="d">{npub[:32]}</span><span class="d">{npub[32:]}</span></span>'


def when(ts, time=True):
    dt = datetime.fromtimestamp(ts, UTC)
    return W.at(dt.strftime("%Y-%m-%d %H:%M:%SZ")) if time else W.day(dt.strftime("%Y-%m-%d"))


def host(url):
    return url.split("://", 1)[1]


def relay_word(url):
    """A relay in a sentence: its host, as a link to its page."""
    return a(W.relay_path(url), d(W.esc(host(url))))


# ---------------------------------------------------------------- the example author
# kinds of the author (author_kind): kind, events, level. KINDS add up to the events seen that an anonymous reader is
# told; WITHHELD are the kinds of the key that are withheld from that reader (kind 4 is an encrypted and a restricted
# kind, sample.WITHHELD_KINDS): a token holder sees them, and their events are in the total of that page.
KINDS = [(1, 1202, "full"), (7, 577, "lean"), (6, 16, "full"), (5, 14, "full"), (30023, 12, "full"),
         (3, 9, "full"), (10002, 6, "full"), (0, 4, "full")]
WITHHELD = [(4, 12, "lean")]
TOTAL = 1840                                           # the events seen, withheld kinds left out
TOTAL_ALL = TOTAL + sum(k[1] for k in WITHHELD)        # the events seen, for a token holder
assert sum(k[1] for k in KINDS) == TOTAL and all(k[0] in S.WITHHELD_KINDS for k in WITHHELD)
assert not any(k[0] in S.WITHHELD_KINDS for k in KINDS)
FIRST_TS, LAST_TS = 1672531201, 1796724012            # the first and the last created_at: 2023-01-01, 2026-12-08

# The current relay list: the kind 10002 of 2026-12-05. It put paid.example.net in the place of nostr.example.org,
# which the list of 2026-10-01 named (the event page reads that older version for an event of 2026-11-28).
LIST_DAY = "2026-12-05"
# The last 90 days, 2026-09-10 to 2026-12-08: 61 events of the author, and 3 more of kind 4 (a restricted kind is
# never expected on a relay and has no presence to count).
E90, E90_WITHHELD = 61, 3
# url, marker, declared since, seen, expected, reason (relay_list[] of the document). Each relay has its own base:
# nos.lol covered fewer windows of the 90 days, so fewer events were expected there.
RELAY_LIST = [("wss://relay.primal.net", "write", "2026-06-18", 61, 61, None),
              ("wss://relay.damus.io", "", "2025-03-14", 59, 61, None),
              ("wss://nos.lol", "", "2025-03-14", 48, 52, None),
              ("wss://paid.example.net", "write", LIST_DAY, None, None, "not_covered"),
              ("wss://inbox.example.org", "read", "2026-06-18", None, None, "not_declared_for_writes")]
WRITE_RELAYS = [r for r in RELAY_LIST if r[1] != "read"]
assert all(r[4] <= E90 for r in RELAY_LIST if r[5] is None)
REASON_WORDS = {
    "not_declared_for_writes": "a read relay: the author does not write there",
    "not_covered": "not covered: the relay refuses history to this installation, so no window holds the author’s events",
    "not_collected": "not collected", "below_retention": "every expected event is below the retention horizon of the relay",
    "no_events": "the author published nothing in the 90 days",
}
# found_on: the relays with the most events of this author. The withheld kinds are in no pair of author_relay.
# url, events, declared in the current list, first_insert_day: the day an event of this author from the relay first
# entered this installation (a day, not an instant; never before the first insert day of the installation).
FOUND_ON = [("wss://relay.damus.io", 1771, True, "2026-01-02"), ("wss://relay.nostr.band", 1702, False, "2026-01-04"),
            ("wss://nostr.wine", 1693, False, "2026-01-03"), ("wss://relay.primal.net", 1640, True, "2026-01-02"),
            ("wss://nos.lol", 1402, True, "2026-01-02"), ("wss://relay.snort.social", 1238, False, "2026-01-06"),
            ("wss://nostr.example.org", 611, False, "2026-02-11"), ("wss://offchain.pub", 402, False, "2026-03-02"),
            ("wss://nostr.mom", 318, False, "2026-01-19"), ("wss://nostr.oxtr.dev", 77, False, "2026-04-27")]
RELAYS_ALL = 37
assert all(ev <= TOTAL and day >= S.STARTED for _, ev, _, day in FOUND_ON)
assert [f[1] for f in FOUND_ON] == sorted((f[1] for f in FOUND_ON), reverse=True)
# the relays not declared that hold 90 % or more of the author's events, listed only with declared_share >= 0.5:
# url, declared_share, provenance months
NOT_DECLARED = [("wss://nostr.wine", 0.58, (9, 11))]
# the events of the 90 days by the number of relays seen holding them (the read of q-142): bucket, events
SPREAD = [((1, 1), 4), ((2, 2), 5), ((3, 5), 17), ((6, 10), 19), ((11, 20), 10), ((21, 50), 5), ((51, None), 1)]
ON_ONE, ON_NO_DECLARED = 4, 2
assert sum(v for _, v in SPREAD) == E90 and SPREAD[0][1] == ON_ONE


# the last eight months of the author, 2026-05 to 2026-12 (so far, to the 8th); 9 of the 16 events of 2026-09 are of the
# 10th or later, so the 90 days hold 9 + 18 + 22 + 12 = 61 events
LAST_MONTHS = [36, 33, 29, 25, 16, 18, 22, 12]
assert 9 + sum(LAST_MONTHS[-3:]) == E90
# the events of kind 4, by month: a token holder's months hold them (3 in the 90 days)
WITHHELD_MONTHS = {"2026-06": 4, "2026-08": 5, "2026-10": 1, "2026-11": 2}
assert sum(WITHHELD_MONTHS.values()) == TOTAL_ALL - TOTAL and WITHHELD_MONTHS["2026-10"] + WITHHELD_MONTHS["2026-11"] == E90_WITHHELD


def months():
    """months[] of the document, 2023-01 to 2026-12 (the month so far): they add up to the events seen."""
    rnd = random.Random(7)
    out = [f"{y}-{m:02d}" for y in (2023, 2024, 2025, 2026) for m in range(1, 13)]
    k = len(LAST_MONTHS)
    vals = [int(26 + 12 * rnd.random() + (i / len(out)) * 12) for i, _ in enumerate(out)]
    vals[-k:] = LAST_MONTHS
    rest = TOTAL - sum(vals)          # spread the difference over the older months, so the sum is exact
    for i in range(len(vals) - k):
        vals[i] += rest // (len(vals) - k) + (1 if i < rest % (len(vals) - k) else 0)
    assert sum(vals) == TOTAL and min(vals) > 0
    return out, vals


MONTHS, MVALS = months()
MVALS_ALL = [v + WITHHELD_MONTHS.get(m, 0) for m, v in zip(MONTHS, MVALS)]
assert sum(MVALS_ALL) == TOTAL_ALL
CHARTS = {
    "author-months": {"form": "months", "src": ["bb.events_of(author, kinds)"], "api": "author-months", "asof": S.AS_OF,
                      "data": {"months": MONTHS, "values": MVALS, "what": "Events of the author per created_at month",
                               "partial_last": "2026-12 so far: to the last created_at, 2026-12-08",
                               "above": "events", "below": "`created_at` month (UTC)", "height": 96}},
}
CHARTS["author-months-all"] = dict(CHARTS["author-months"], api="author-months-all",
                                   data=dict(CHARTS["author-months"]["data"], values=MVALS_ALL))
API = {
    "author-months": (JSON, f"SELECT toStartOfMonth(toDateTime(created_at)) AS month, count() AS events\n"
                            f"FROM bb.events_of(author = '{S.PUBKEY}', kinds = [])\nGROUP BY month\nORDER BY month;"),
}
API["author-months-all"] = API["author-months"]
LEFT_OUT = "withheld kinds left out"               # the words of a count of an author that an anonymous reader is told


# ---------------------------------------------------------------- the head: the title, the facts, the lines of answer
def head(npub=S.NPUB, pubkey=S.PUBKEY, name=S.NAME, nip05=S.NIP05, total=TOTAL, first=FIRST_TS, last=LAST_TS, json=JSON,
         left_out=True):
    """The title is the key in full. The facts: the avatar that the page draws from the key, the name and the NIP-05
    name as the profile states them, the events seen, the first and the last created_at. left_out: the reader is
    anonymous, so the events seen leave the withheld kinds out, and the line says so."""
    who = (f'<span class="d" lang="">{W.esc(name)}</span>' if name else '<span class="muted">no profile stored</span>')
    sub = [f'<span class="who">{avatar(pubkey, 20)}{who}</span>']
    if nip05:
        sub.append(f'<span class="d" lang="">{W.esc(nip05)}</span> <span class="muted">(as written, not checked)</span>')
    sub += [f"{n(total)} events seen" + (f' <span class="muted">({a("/about", LEFT_OUT)})</span>' if left_out else ""),
            f"{when(first, time=False)} to {when(last, time=False)}"]
    return W.title("Author", full(npub), json=json, sub=sub)


def line_declared():
    """Line 1: relay_list of the document. Each relay has its own base; a relay with nothing expected says why, in
    two words."""
    parts = []
    for url, marker, since, seen, exp, reason in WRITE_RELAYS:
        short = {"not_covered": "not covered", "not_collected": "not collected", "below_retention": "below retention",
                 "no_events": "no events"}.get(reason)
        parts.append(f'<span class="nowrap">{relay_word(url)} {f"{n(seen)} of {n(exp)}" if reason is None else short}</span>')
    return (f'<p class="first">Declares {n(len(WRITE_RELAYS))} write relays '
            f'<span class="aside-w nowrap">(kind {d(10002)} of {W.day(LIST_DAY)})</span></p>'
            f"<p>Seen of {a('#declared', 'expected')}, last {d(90)} days: " + SEP.join(parts) + "</p>")


def line_no_list():
    return ('<p class="first">No relay list of this key is stored here. '
            '<span class="aside-w">The outbox check needs one.</span></p>')


def line_seen(declared=True):
    """Line 2: found_on of the document, and the read of the 90 days (q-142)."""
    tail = f'{SEP}<span class="nowrap">{n(ON_NO_DECLARED)} on no declared relay</span>' if declared else ""
    return (W.provisional("q-142")
            + f"<p>Seen on {a('#found', n(RELAYS_ALL) + ' relays')} in all. In {d(90)} days: "
              f'<span class="nowrap">{a("#spread", n(ON_ONE) + " events")} on one relay only</span>{tail}</p>')


ANSWER_SQL = (f"SELECT url, marker\nFROM bb.current_relay_list\nWHERE pubkey = '{S.PUBKEY}';\n\n"
              f"SELECT relay_url, sum(n) AS events\nFROM bb.author_relay\nWHERE pubkey = '{S.PUBKEY}'\nGROUP BY relay_url\n"
              "ORDER BY events DESC;")


def answer(lines, json=JSON, sql=ANSWER_SQL, views=("bb.current_relay_list", "bb.author_relay"), left_out=True):
    note = (f'<p class="cap">In these lines: {LEFT_OUT}. Their events are listed for the operator only.</p>' if left_out else "")
    return ('<section class="answer" aria-label="The answer in short">' + "".join(lines) + note
            + W.src(list(views), json=json, sql=sql) + "</section>")


# ---------------------------------------------------------------- the blocks
def seen_cell(url, seen, exp):
    """"151 of 155" with its meter: the solid part was seen there, the outline was expected and not seen."""
    link = a(f"/events?authors={S.NPUB}&relay={url}&since=2026-09-10", n(seen))
    meter = W.meter([(seen, "ok", f"seen {seen:,}"), (exp - seen, "none", f"expected and not seen {exp - seen:,}")],
                    f"{host(url)}: seen {seen:,} of {exp:,} expected")
    return f'<span class="with-meter"><span class="nowrap">{link} of {n(exp)}</span>{meter}</span>'


EXPECTED_WORDS = ("An event is <b>expected</b> on a relay when the author declared the relay at the <code>created_at</code> "
                  "of the event, the event is inside a window that the relay covered, and it is above the retention "
                  "horizon of the relay. <b>Seen</b>: the relay was seen holding it.")


def declared_block():
    rows = []
    for url, marker, since, seen, exp, reason in RELAY_LIST:
        mk = d(marker) if marker else '<span class="words muted">none</span>'
        cell = seen_cell(url, seen, exp) if reason is None else REASON_WORDS[reason]
        rows.append([W.relay(url), mk, W.day(since), cell])
    cols = [C("Relay", "key"), C("Marker", "val", r=True, k="marker"), C("Declared since", "val", k="declared since"),
            C(f"Seen of expected, {q(90, 'd')}", "words", k="seen of expected")]
    return W.block(
        "declared", "Declared relays",
        W.say(EXPECTED_WORDS) + W.table(cols, rows, size="mid")
        + W.cap(f"The relays of the current kind {d(10002)}, of {W.day(LIST_DAY)}. A relay with no marker is declared for "
                f"reading and for writing. Each relay has its own base: of the {n(E90)} events of the {d(90)} days, those "
                "outside its covered windows or below its retention horizon are not expected there. A count is a link "
                "to the events of the author that were seen there."),
        aside=f"outbox check{SEP}last {q(90, 'days')}{SEP}to {W.day(S.COMPLETE_TO)}",
        source=W.src(["bb.current_relay_list", "bb.write_relay_span", "bb.coverage", "bb.retention", "bb.author_relay"],
                     json=JSON, sql_doc="api#author"))   # the query of the outbox check is 80 lines: its text in the docs


def no_list_block(json=JSON, pubkey=S.PUBKEY):
    return W.block("declared", "Declared relays",
                   W.say(nothing("No relay list stored") + f": the outbox check compares the events of the author with the "
                         f"relays of their kind {d(10002)}, and no version of it was seen here. A list that no collected "
                         "relay served is not known to this installation."),
                   aside="outbox check",
                   source=W.src(["bb.current_relay_list"], json=json,
                                sql=f"SELECT url, marker\nFROM bb.current_relay_list\nWHERE pubkey = '{pubkey}';"))


def found_block(declared=True, span=7):
    rows = []
    for url, ev, decl, first in FOUND_ON:
        rows.append([W.relay(url), a(f"/events?authors={S.NPUB}&relay={url}", n(ev)),
                     f'<span class="words">{"yes" if decl else "no"}</span>', W.day(first)])
    cols = [C("Relay", "key"), C("Events", "num", r=True, k="events"), C("Declared", "val", k="declared"),
            C("First insert day", "val", k="first insert day")]
    if not declared:                    # no relay list is stored: the column would hold one value on every row
        rows, cols = [r[:2] + r[3:] for r in rows], cols[:2] + cols[3:]
    more = ""
    if declared:
        found = "".join(
            f"<li>{relay_word(u)}{SEP}{n(ev)} of {n(TOTAL)} events ({W.pct(ev / TOTAL)}){SEP}"
            f"{W.pct(ds)} of the events it holds come from authors who declare it{SEP}"
            f"provenance recorded for {d(pm[0])} of {d(pm[1])} months</li>"
            for u, ds, pm in NOT_DECLARED for ev in [dict((f[0], f[1]) for f in FOUND_ON)[u]])
        more = ('<h3 class="minor">Not declared, holds 90 % or more</h3>' + f'<ul class="found">{found}</ul>'
                + W.cap("A relay that holds most of the author’s events is listed only when most of its events come from "
                        "authors who declare it: an aggregator or an inbox relay holds them because other clients send "
                        "them there."))
    return W.provisional("their names in the author document") + W.block(
        "found", "Where the events are",
        W.table(cols, rows, size="mid")
        + W.cap("First insert day: the day an event of this author from the relay first entered this installation. "
                + LEFT_OUT[0].upper() + LEFT_OUT[1:] + ": they are in no count of a relay.")
        + more,
        aside=f"the {n(len(FOUND_ON))} of {n(RELAYS_ALL)} relays with the most events", span=span,
        source=W.src(["bb.author_relay", "bb.relay_declared"], json=JSON,
                     sql=f"SELECT relay_url, sum(n) AS events, min(first_insert_day) AS first_seen\nFROM bb.author_relay\n"
                         f"WHERE pubkey = '{S.PUBKEY}'\nGROUP BY relay_url\nORDER BY events DESC\nLIMIT 10;"))


def bucket_words(lo, hi):
    if hi is None:
        return f"{d(lo)} or more"
    if lo == hi:
        return f"{d(lo)} relay" + ("" if lo == 1 else "s")
    return f"{d(lo)} to {d(hi)}"


def spread_block(declared=True, span=5, operator=False):
    """Relays per event, 90 days: the events of the author by the number of relays seen holding them. A read with a
    cap (q-142: the latest 2,000 events of the window): it says how many events it counted."""
    top = max(v for _, v in SPREAD)
    rows = []
    for (lo, hi), v in SPREAD:
        bar = (f'<svg class="ch ch-rankbar" width="100%" height="8" aria-hidden="true">'
               f'<rect x="0" y="0" width="{v / top * 100:.2f}%" height="8" class="bar"/></svg>')
        rows.append([bucket_words(lo, hi), n(v), W.pct(v / E90), bar])
    cols = [C("Relays seen holding it", "key"), C("Events", "num"), C("Share", "num"), C("", cls="barc")]
    figs = [("On one relay only", n(ON_ONE), f"of {n(E90)} events")]
    if declared:
        figs.append(("On no declared relay", n(ON_NO_DECLARED), f"of {n(E90)} events"))
    counted = (f"Counted: {n(E90)} of the {n(E90 + E90_WITHHELD)} events of the author with a <code>created_at</code> in the "
               f"last {d(90)} days; the {n(E90_WITHHELD)} events of a restricted kind have no presence to count."
               if operator else
               f"Counted: all {n(E90)} events of the author with a <code>created_at</code> in the last {d(90)} days, "
               f"{LEFT_OUT}.")
    return W.provisional("q-142") + W.block(
        "spread", f"Relays per event, {q(90, 'days')}",
        W.figs(figs, "Relays per event in short")
        + W.table(cols, rows, form="plain", extra_cls="ranked dist")
        + W.cap(f"{counted} The read takes at most the latest {n(2000)} events of the window. A relay counts when it "
                "was seen holding the event at any time."),
        aside=f"to {W.day(S.COMPLETE_TO)}", span=span,
        source=W.src(["bb.events_of(author, kinds)", "bb.sightings_of(id)"], json=f"{JSON}?last=90d",
                     sql=f"SELECT relays, count() AS events\nFROM (\n  SELECT e.id, uniqExact(s.relay_url) AS relays\n"
                         f"  FROM bb.events_of(author = '{S.PUBKEY}', kinds = []) AS e\n"
                         "  LEFT JOIN bb.sighting AS s ON s.id = e.id AND s.created_at = e.created_at\n"
                         "  WHERE e.created_at >= toUnixTimestamp('2026-09-10')\n  GROUP BY e.id\n)\nGROUP BY relays\nORDER BY relays;"))


# what is kept of a kind, in the words of the vocabulary, with the level word beside it
KEPT_WORDS = {"full": "kept", "lean": "kept without content; counts are exact",
              "meta": "kept without content, tags and signature; counts are exact"}


def kept_cell(kind, level):
    return "kept without the ciphertext" if kind in S.ENCRYPTED_KINDS and level == "lean" else KEPT_WORDS[level]


def kinds_rows(kinds, withheld, npub, operator):
    rows = [[a(f"/kinds/{k}", d(k)), a(f"/events?authors={npub}&kinds={k}", n(c)), d(lv), kept_cell(k, lv)] for k, c, lv in kinds]
    for k, c, lv in withheld:
        # a token holder sees the count and the list; an anonymous reader the kind and the words, no count and no link
        events = a(f"/events?authors={npub}&kinds={k}", n(c)) if operator else f'<span class="words">{S.WITHHELD_WORDS}</span>'
        rows.append([a(f"/kinds/{k}", d(k)), events, d(lv), kept_cell(k, lv)])
    if operator:
        rows.sort(key=lambda r: -int(re.sub(r"<[^>]+>|,", "", r[1])))
    return rows


# read as a list, "kept without content" needs no label: the words say what they are
KIND_COLS = [C("Kind", "key"), C("Events", "num", r=True, k="events"), C("Level", "val"), C("What is kept", "words", k="")]


def kinds_block(operator=False, kinds=KINDS, withheld=WITHHELD, npub=S.NPUB, pubkey=S.PUBKEY, json=JSON, total=None, span=7, extra=""):
    total = total if total is not None else (TOTAL_ALL if operator else TOTAL)
    aside = f"{n(total)} events seen" + ("" if operator or not withheld else f"{SEP}{LEFT_OUT}")
    return W.block("kinds", "Events by kind",
                   W.table(KIND_COLS, kinds_rows(kinds, withheld, npub, operator), size="mid") + extra,
                   aside=aside, span=span,
                   source=W.src(["bb.author_kind"], json=json,
                                sql=f"SELECT kind, sum(n) AS events\nFROM bb.author_kind\nWHERE pubkey = '{pubkey}'\n"
                                    "GROUP BY kind\nORDER BY events DESC;"))


def kind_list(kinds):
    return ("kind " if len(kinds) == 1 else "kinds ") + ", ".join(d(k) for k in kinds)


def kept_block(kinds=KINDS + WITHHELD, json=JSON, span=5):
    """What is kept of this key: facts of this installation about the kinds of this key. It promises nothing: the
    project handles no removal requests, and the contact is the operator's."""
    plain = [(k, lv) for k, _, lv in kinds if k not in S.ENCRYPTED_KINDS]
    by = {lv: [k for k, l2 in plain if l2 == lv] for lv in ("full", "lean", "meta")}
    enc = [k for k, _, _ in kinds if k in S.ENCRYPTED_KINDS]
    paras = ["This installation stores public events that relays serve. It collects by relay, not by author."]
    levels = []
    if by["full"]:
        levels.append(f"Kept in full: {kind_list(by['full'])}.")
    if by["lean"]:
        levels.append(f"Kept without content: {kind_list(by['lean'])} (level {d('lean')}).")
    if by["meta"]:
        levels.append(f"Kept without content, tags and signature: {kind_list(by['meta'])} (level {d('meta')}).")
    if levels:
        paras.append(" ".join(levels))
    if enc:
        paras.append(f"Encrypted kinds ({', '.join(d(k) for k in enc)}): the ciphertext is not kept. The id, the time, the "
                     "tags and the signature are. BigBrotr never decrypts.")
    paras.append("A deletion request is stored and marks its targets. The marked events stay in the record of this "
                 "installation; an anonymous reader sees them without content, tags and signature.")
    if S.IDENTITY_NAME:
        paras.append(f"The operator of this installation: {W.esc(S.IDENTITY_NAME)}, "
                     f'<a href="mailto:{S.CONTACT}">{S.CONTACT}</a>')
    return W.block("kept", "What is kept of this key", '<div class="kept">' + "".join(f"<p>{x}</p>" for x in paras) + "</div>",
                   span=span, source=W.src(["bb.author_kind"], json=json, words="levels and identity: <code>/v1/meta</code>",
                                           sql=f"SELECT kind, level\nFROM bb.author_kind\nWHERE pubkey = '{S.PUBKEY}'\nGROUP BY kind, level;"))


def activity_block(operator=False):
    """Events per month. An anonymous reader's months leave the withheld kinds out, and the head says so."""
    return W.block("activity", "Activity", W.chart("author-months-all" if operator else "author-months"),
                   aside=f"events per <code>created_at</code> month{SEP}{W.day('2023-01')} to {W.day('2026-12')}, so far"
                         + ("" if operator else f"{SEP}{LEFT_OUT}"), span=12)


DM_ROW = (E.hid("dm-1208"), 1796695200, 4, "", "lean")          # one event of kind 4: a token holder sees it in the list


def latest_block(operator=False):
    """The author's newest events of every kind. An anonymous reader gets no event of a withheld kind in the list:
    one line says how many there are."""
    rows = [E.ROWS[0],
            (E.hid("reaction-1207"), 1796670131, 7, "", "lean"),
            (E.hid("relay-list-1205"), 1796459400, 10002, "", "full"),
            (EV.KIND5, 1796379160, 5, "", "full"),
            E.ROWS[1]]
    if operator:
        rows = sorted(rows[:4] + [DM_ROW], key=lambda r: -r[1])
        note = ""
    else:
        note = "".join(f'<p class="more">Events of kind {a(f"/kinds/{k}", d(k))}: {S.WITHHELD_WORDS}.</p>' for k, _, _ in WITHHELD)
    return W.block("latest", "Latest events",
                   E.events_table(rows, with_author=False) + note
                   + f'<p class="more">{a(f"/events?authors={S.NPUB}", f"All events of this author, newest first")}</p>',
                   aside="newest first",
                   source=W.src(["bb.events_of(author, kinds)"], json=f"/v1/events?authors={S.NPUB}",
                                sql=f"SELECT id, kind, created_at, level, content\nFROM bb.events_of(author = '{S.PUBKEY}', kinds = [])\n"
                                    "ORDER BY created_at DESC, id ASC\nLIMIT 5;"))


def profile_block():
    """The "about" text of the current kind 0, as its author wrote it; the name and the NIP-05 name are in the facts."""
    body = (f'<p class="p-about" lang="" data-check-skip="record dots">{W.esc(ABOUT)}</p>'
            + W.cap(f"The kind {d(0)} of {when(1795012003)}: the current one of {n(4)} versions stored here. A name and "
                    "a text of a profile are what its author wrote; nothing in them is checked."))
    return W.block("profile", "Profile", body, aside=f"kind {d(0)}{SEP}event {E.short_link(E.hid('profile-v4'))}",
                   source=W.src(["bb.current_profile"], json=JSON,
                                sql=f"SELECT created_at, id, content\nFROM bb.current_profile\nWHERE pubkey = '{S.PUBKEY}';"))


# ---------------------------------------------------------------- the page
# the share text of the anonymous page: the count that this page shows, the withheld kinds left out
DESCRIPTION = (f"{TOTAL:,} events seen, {datetime.fromtimestamp(FIRST_TS, UTC):%Y-%m-%d} to "
               f"{datetime.fromtimestamp(LAST_TS, UTC):%Y-%m-%d}, on {RELAYS_ALL} relays.")


def body(operator=False, relay_list=True, lines_after="", after_spread="", after_profile=""):
    """The author page of the example key. operator: a token holder, for whom the withheld kinds are links and rows.
    relay_list False: no kind 10002 of the key is stored. lines_after: one more line of answer (the deletion requests,
    v0.8). after_spread: the block of the deletion requests. after_profile: the blocks of v0.10."""
    lines = [line_declared() if relay_list else line_no_list(), line_seen(declared=relay_list)] + ([lines_after] if lines_after else [])
    return (head(total=TOTAL_ALL if operator else TOTAL, left_out=not operator)
            + "\n" + answer(lines, left_out=not operator)
            + "\n" + W.grid(declared_block() if relay_list else no_list_block())
            + "\n" + W.grid(found_block(declared=relay_list), spread_block(declared=relay_list, operator=operator))
            + (("\n" + W.grid(after_spread)) if after_spread else "")
            + "\n" + W.grid(kinds_block(operator), kept_block())
            + "\n" + W.grid(activity_block(operator))
            + "\n" + W.grid(latest_block(operator))
            + "\n" + W.grid(profile_block())
            + (("\n" + after_profile) if after_profile else ""))


def page(file, state, operator=False, route=PATH, **kw):
    """One file of the example author. An anonymous page carries its share text: the key cut, counts and dates; never
    the name of the profile (web.md#share)."""
    share = {} if operator else dict(operator=False, public=True, share_title=NPUB_SHORT, description=DESCRIPTION)
    return W.Page(file, route, f"Author {NPUB_SHORT}", body(operator=operator, **kw), json=JSON,
                  cli=f"bigbrotr author {S.NPUB}", state=state, **share)


def author_page():
    return page("author.html", "an anonymous reader, public mode: an author with a profile and a relay list; a withheld "
                               "kind is named, with no count and no list")


def operator_page():
    return page("author-operator.html", "a token holder: the events of a withheld kind are counted, linked and listed", operator=True)


def no_relay_list_page():
    return page("author-no-relay-list.html", "no kind 10002 of the key is stored: no outbox check", relay_list=False)


# ---------------------------------------------------------------- a gift-wrap key
GW_PUB = E.hid("gift-wrap-key")
GW_NPUB = npub1(GW_PUB)
GW_JSON = f"/v1/authors/{GW_NPUB}"
GW_KINDS = [(1059, 3, "lean")]


def gift_wrap_page():
    """A key whose every event is a kind 1059 gift wrap, as a token holder sees it. Kind 1059 is a withheld kind: an
    anonymous reader of this page gets the title, the first line and the kind with the words "listed for the operator
    only", and no count, no date and no list."""
    lines = [f'<p class="first">Every event of this key is a kind {d(1059)} gift wrap</p>',
             "<p>It is in no author statistic. Each gift wrap is signed by a fresh random key, so such a key is not a "
             "person.</p>"]
    latest = W.block("latest", "Latest events",
                     E.events_table([(E.hid(f"gw{i}"), ts, 1059, "", "lean") for i, ts in
                                     enumerate((1796640988, 1795902117, 1795310402))], with_author=False),
                     aside="newest first",
                     source=W.src(["bb.events_of(author, kinds)"], json=f"/v1/events?authors={GW_NPUB}",
                                  sql=f"SELECT id, created_at, kind\nFROM bb.events_of(author = '{GW_PUB}', kinds = [])\n"
                                      "ORDER BY created_at DESC, id\nLIMIT 10;"))
    profile = W.block("profile", "Profile", W.say(nothing("No profile stored") + f": no kind {d(0)} of this key is stored here."),
                      source=W.src(["bb.current_profile"], json=GW_JSON,
                                   sql=f"SELECT created_at, id, content\nFROM bb.current_profile\nWHERE pubkey = '{GW_PUB}';"))
    body_ = (head(GW_NPUB, GW_PUB, None, None, 3, 1795310402, 1796640988, GW_JSON, left_out=False)
             + "\n" + answer(lines, GW_JSON, f"SELECT kind, sum(n) AS events\nFROM bb.author_kind\nWHERE pubkey = '{GW_PUB}'\nGROUP BY kind;",
                             views=("bb.author_kind",), left_out=False)
             + "\n" + W.grid(no_list_block(GW_JSON, GW_PUB))
             + "\n" + W.grid(kinds_block(True, [], GW_KINDS, GW_NPUB, GW_PUB, GW_JSON, 3,
                                         extra=W.say(f"Level <code>lean</code> by the rule <code>encrypted = \"lean\"</code>.")),
                             kept_block(GW_KINDS, GW_JSON))
             + "\n" + W.grid(latest)
             + "\n" + W.grid(profile))
    return W.Page("author-gift-wrap.html", f"/authors/{GW_NPUB}", f"Author {GW_NPUB[:9]}…{GW_NPUB[-5:]}", body_, json=GW_JSON,
                  cli=f"bigbrotr author {GW_NPUB}",
                  state="a token holder: a gift-wrap key, every event is a kind 1059 gift wrap, no profile")


# ---------------------------------------------------------------- not found, and not found yet
NOT_HERE = "An event that none of the relays this installation collects from served is not here."


def not_found_page():
    npub = npub1(E.hid("missing-author"))
    body_ = (W.title("Author", full(npub), json=f"/v1/authors/{npub}")
             # an anonymous reader followed a link: the next steps are the box and the list of relays, not commands
             + "\n" + W.notice("note", nothing("No author with this key in the record"),
                               "No event of this key was seen by this installation, and the index is complete.", NOT_HERE)
             + "\n" + W.ubox(npub)
             + "\n" + W.cap(f"HTTP {d(404)} <code>not-found</code>{SEP}{a('/relays', 'The relays it collects from')}"))
    return W.Page("author-not-found.html", f"/authors/{npub}", "Author not found", body_, json=f"/v1/authors/{npub}",
                  status=404, operator=False, public=True, own_box=True,
                  state="404 not-found, an anonymous reader: no event of this key was seen")


def index_incomplete_page():
    npub = npub1(E.hid("indexing-author"))
    body_ = (W.title("Author", full(npub), json=f"/v1/authors/{npub}")
             + "\n" + break_ways(W.notice("warn", f"Not found yet: the index is incomplete for insert day {W.day('2026-12-08')} ({q(73, '%')})",
                               "Events of this key may be in the record. The author index of that day is being rebuilt, and a key is "
                               "found only when its day is complete. “Not found” would be wrong now.",
                               f"Try again in {q(30, 's')} (the answer carries <code>Retry-After: 30</code>), or follow the "
                               f"rebuild on the {a('/status', 'status page')}: its derived line reads “1 insert day marked: "
                               f"{d('2026-12-08')}, {q(73, '%')}”.",
                               ways=[f"bigbrotr author {npub}", "bigbrotr status"]), npub)
             + "\n" + W.cap(f"HTTP {d(503)} <code>index-incomplete</code>{SEP}{a('/status', 'status page')}"))
    return W.Page("author-index-incomplete.html", f"/authors/{npub}", "Author: not found yet", body_,
                  json=f"/v1/authors/{npub}", status=503, as_of=W.at("2026-12-09 10:44:05Z"),
                  state="503 index-incomplete: the author index of an insert day is being rebuilt")


def pages():
    return [author_page(), operator_page(), no_relay_list_page(), gift_wrap_page(), not_found_page(), index_incomplete_page()]
