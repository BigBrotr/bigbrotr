"""Event list (`/events?…`): a form with the NIP-01 filter fields and the order, a table of events, a "next page"
link with the cursor, and the count with its basis (web.md#events, api.md#res-events, api.md#query-encoding).

A column that would hold one value on every row is not drawn: Author with one author in the filter, Kind with one
kind. The folded filter line prints `since` and `until` as dates. A marked event stays in the list with its mark
beside its level; an anonymous reader sees it without content. A filter that selects a withheld kind, from an
anonymous reader, draws no row of that kind and says "listed for the operator only"; the count stands only for all
collected relays together and a day or a month that has ended.

Files: events.html (an anonymous reader: an author's notes and articles, newest first), events-arrival.html (by
arrival, the last page: "check for new events"), events-too-broad.html (422 query-too-broad: the fields to add, as
links), events-skip-kind.html (a kind that this installation does not collect), events-cursor-mismatch.html (400),
events-withheld.html (an anonymous reader, a withheld kind over a month that has ended, over all relays: the words and
the count), events-withheld-author.html (the same kind with an author in the filter: the words, no count),
events-withheld-mixed.html (a withheld kind and another kind in a filter that names a relay: the rows of the other
kind, the words, no count).
"""
import hashlib
from datetime import datetime, timezone
from urllib.parse import quote

import sample as S
import web as W
from routes.event import ADDR_ID, DEL_ID, OLD_ID, npub1
from web import C, SEP, a, d, n, q

UTC = timezone.utc
NPUB_SHORT = f"{S.NPUB[:17]}…{S.NPUB[-7:]}"      # one cut of an npub on every page


def hid(label):
    """A made-up id: 64 hex characters from a label, so the specimen keeps the same ids at every build."""
    return hashlib.sha256(label.encode()).hexdigest()


def when(ts):
    return W.at(datetime.fromtimestamp(ts, UTC).strftime("%Y-%m-%d %H:%M:%SZ"))


def short_link(eid):
    return a(f"/events/{eid}", f'<span class="d" title="{eid}">{eid[:4]}…{eid[-4:]}</span>')


def author_cell(npub=S.NPUB, name=S.NAME):
    return W.key_cell(npub, name)


KIND_NAME = S.KIND_NAME

# an author's notes and articles, newest first (the example of api.md#res-events, then older ones)
ROWS = [
    ("c25bcd77" + hid("gm")[8:60] + "ea93", 1796724012, 1, "gm. backfill of 2023 done on my box", "full"),
    (ADDR_ID, 1796123460, 30023, "# Relay overlap, November 2026 · This month I counted, for each note of kind 1, how many of the collected relays served it.", "full"),
    (hid("n3"), 1796049310, 1, "Does anyone run a relay that keeps more than 90 days of reactions? Asking for the retention numbers.", "full"),
    (hid("n4"), 1795977201, 1, "The census says 61 relays are flaky this week. Most of them answer, just slowly.", "full"),
    (S.EID, S.CREATED_AT, 1, "Ran the relay overlap numbers again on last month. Most notes are on five relays or fewer, and the three largest relays hold about half of them.", "full"),
    (hid("n6"), 1795790420, 1, "Note to self: a relay that refuses history is not a relay without history.", "full"),
    (hid("n7"), 1795611009, 1, "Second try at the outbox numbers: 97 % of my notes are where I say I write. The rest are on a paid relay that refuses reads.", "full"),
    (DEL_ID, 1795701600, 1, "Testing the outbox numbers on a fresh key. Please ignore, I will delete this.", "full"),
    (OLD_ID, 1795530000, 30023, "# Relay overlap, November 2026 (draft) · This month I counted, for each note of kind 1, how many relays served it.", "full"),
    (hid("n9"), 1795402211, 1, "Ok, the arrival order walk works: every new event once, even the old ones that history finds.", "full"),
    (hid("n10"), 1795240077, 1, "Moving to a new client today. If you see this twice, the old one still works.", "full"),
]
ROWS.sort(key=lambda r: -r[1])                  # newest first, as the list
FILTER = {"authors": S.NPUB, "kinds": "1, 30023", "since": "1793491200", "limit": "10"}
QS = f"authors={S.NPUB}&kinds=1,30023&since=1793491200&limit=10"
QUERY = f'bigbrotr query \'{{"authors":["{S.PUBKEY}"],"kinds":[1,30023],"since":1793491200}}\' --limit 10'
FHASH = "44e0c1f9a2b7d356"       # the filter hash of this filter (api.md#res-events, #pages)
CURSOR = W.cursor([ROWS[9][1], ROWS[9][0]], FHASH)      # the last row of the page (created_at, full id) and the filter hash


def content_cell(text, level, hidden=None):
    """hidden: the words of a mark that holds the content back from an anonymous reader (web.md#events)."""
    if hidden:
        return f'<span class="muted">not shown: {hidden}</span>'
    if level != "full":
        return W.unknown("content not kept")        # the Level column says which level
    if not text:                                   # a relay list or a deletion request: the data is in the tags
        return '<span class="muted">empty: the data is in the tags</span>'
    cut = text if len(text) <= 140 else text[:138].rsplit(" ", 1)[0] + " …"
    # content from strangers: mono, as on the event page, in no language that the page can name; a dot in it is their
    # character, not our separator
    return f'<span class="stranger" lang="" data-check-skip="record dots">{W.esc(cut)}</span>'


def kind_cell(kind):
    # the number links to its kind page; the name in the text face, as in the facts
    return f"{a(f'/kinds/{kind}', d(kind))} <span class=\"unit\">{KIND_NAME.get(kind, '')}</span>"


# The marks of an item, beside its level, in the words of the vocabulary (marks of the item, api.md#res-events).
MARKS = {DEL_ID: "deletion requested", OLD_ID: "replaced"}
# a mark that holds the content, the tags and the signature back from an anonymous reader in public mode
HELD_BACK = {"deletion requested": "the author asked to delete it", "vanish requested": "the author asked to vanish",
             "expired": "expired"}


def events_table(rows, with_author=True, with_kind=True, public=False):
    """The rows of an event list. with_author, with_kind: a column that would hold one value on every row is not
    drawn (one author in the filter, one kind). public: an anonymous reader in public mode sees an item marked
    deletion requested, vanish requested or expired without its content."""
    cols = [C("<code>created_at</code>", "time", k="created_at")]
    if with_kind:
        cols.append(C("Kind", "val", r=True))
    if with_author:
        cols.append(C("Author", "val"))
    cols += [C("Content", "words", br=True, k=""), C("Level", "val"), C("Id", "val")]
    out = []
    for eid, ts, kind, text, level in rows:
        cells = [when(ts)] + ([kind_cell(kind)] if with_kind else [])
        if with_author:
            cells.append(author_cell())
        mark = MARKS.get(eid)
        hidden = HELD_BACK.get(mark) if public else None
        cells += [content_cell(text, level, hidden), d(level) + (f'{SEP}<span class="words">{mark}</span>' if mark else ""),
                  short_link(eid)]
        out.append(cells)
    return W.table(cols, out, size="wide")


def order_field(current="created"):
    opts = [("created", "newest first"), ("arrival", "by arrival")]
    radios = "".join(f'<label class="opt"><input type="radio" name="order" value="{v}"{" checked" if v == current else ""}> '
                     f"{w} <code>{v}</code></label>" for v, w in opts)
    return f'<fieldset class="f order"><legend>Order <code>order</code></legend>{radios}</fieldset>'


def filter_form(values, order="created"):
    v = values
    tag = next((k for k in v if k.startswith("#")), "#t")       # the tag letter of the filter, #t when it has none
    fields = [
        W.field("ids", "By id", v.get("ids", ""), "hex, note1, nevent1"),
        W.field("coordinates", "By coordinate", v.get("coordinates", ""), "naddr1, kind:pubkey:d"),
        W.field("authors", "By author", v.get("authors", ""), "hex, npub1, nprofile1", wide=True),
        W.field("kinds", "Of kind", v.get("kinds", ""), "1, 30023"),
        W.field(tag, "With tag value", v.get(tag, ""), "one value"),
        W.field("since", "Created from", v.get("since", ""), "seconds"),
        W.field("until", "Created until", v.get("until", ""), "seconds"),
        W.field("relay", "Seen on relay", v.get("relay", ""), "wss://…"),
        W.field("limit", "Rows per page", v.get("limit", ""), "100, max 500"),
        order_field(order),
    ]
    # web.md#events: the URL is the filter. The fields fold into one line that names the active filter, so the list is
    # in the first screen at every width; no script opens it.
    def one(k, val):
        if k in ("since", "until") and val.isdigit():      # a date for people; the seconds of the filter in the title
            at_ = W.at(f"{datetime.fromtimestamp(int(val), UTC):%Y-%m-%d %H:%M}Z")
            return f'<span class="nowrap" title="{k} {val}">created {"from" if k == "since" else "until"} {at_}</span>'
        if k in ("since", "until"):                        # a day or a month, as the parameter takes it: the day whole
            return f'<span class="nowrap">created {"from" if k == "since" else "until"} {W.day(W.esc(val))}</span>'
        shown = f"{val[:17]}…{val[-7:]}" if len(val) > 40 else val.replace(", ", ",\u00a0")
        return f'<span class="nowrap"><code>{W.esc(k)}</code> {d(W.esc(shown))}</span>'      # a key never parts from its value
    active = [one(k, val) for k, val in v.items()]
    active.append(f'<span class="nowrap"><code>order</code> {d(order)}</span>')
    summary = "Filter: " + SEP.join(active)
    return (f'<details class="filters"><summary>{summary}</summary>'
            + W.form("/events", fields, "Show events") + "</details>")


def count_line(count, basis, extra="", count_qs=None, words="events match"):
    """The count of the filter, exact. Its basis is a word for a researcher: it is in the title of the count and in
    the JSON, not in the line."""
    js = f"{SEP}<a href=\"/v1/count?{W.esc(count_qs)}\"><span class=\"nowrap\">count as JSON</span></a>" if count_qs else ""
    return W.say(f'<span title="basis: {W.esc(basis)}">{n(count)} {words}</span>{SEP}exact{extra}{js}')


def sizes(qs):
    """The three page sizes as links: the same filter with another limit."""
    base = "&".join(x for x in qs.split("&") if not x.startswith("limit="))
    return [(k, f"/events?{base}&limit={k}", False) for k in (50, 100, 500)]


def src_events(qs, sql):
    return W.src(["bb.events_of(author, kinds)"], json=f"/v1/events?{qs}", sql=sql)


def events_page():
    sql = (f"SELECT id, kind, created_at, level, content\nFROM bb.events_of(author = '{S.PUBKEY}', kinds = [1, 30023])\n"
           "WHERE created_at >= 1793491200\nORDER BY created_at DESC, id ASC\nLIMIT 10;")
    blk = W.block("list", "Events",
                  count_line(21, "distinct ids, events key", count_qs=f"authors={S.NPUB}&kinds=1,30023&since=1793491200")
                  + events_table(ROWS[:10], with_author=False, public=True)      # one author in the filter: no Author column
                  + W.pager(f"events {d(1)} to {d(10)} of {n(21)}", f"/events?{QS}&cursor={CURSOR}", sizes=sizes(QS)),
                  aside=f"newest first{SEP}{d('created_at')} DESC, id ASC",
                  source=src_events(QS, sql))
    body = (W.title("Events", None, json=f"/v1/events?{QS}",
                    sub=["order: newest first", "the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form(FILTER) + "\n" + blk)
    return W.Page("events.html", f"/events?{QS}", "Events", body, place="Events", json=f"/v1/events?{QS}",
                  cli=QUERY, operator=False, public=True,
                  description=f"21 events of one author, kinds 1 and 30023, created from 2026-11-01. As of {S.AS_OF:%Y-%m-%d}.",
                  state="an anonymous reader: an author's notes and articles, newest first")


# ---------------------------------------------------------------- by arrival: the last page
ARRIVAL = [
    (hid("a1"), 1796812931, 1, "Back online after the power cut. Did I miss anything?", "full"),
    (hid("a2"), 1672617600, 1, "Happy new year from the old relay. 2023 will be the year of the relay.", "full"),
    (hid("a3"), 1796812933, 1, "the new census numbers are up", "full"),
    (hid("a4"), 1704067261, 1, "First note of 2024, written on a train with no signal.", "full"),
    (hid("a5"), 1796812934, 1, "gm", "full"),
]
# arrived_ms of each row (api.md#arrival): the time w of the epoch of its by_arrival row; epochs of 2 s
ARRIVED = [(1290439, "2026-12-09 10:42:12.104Z"), (1290439, "2026-12-09 10:42:12.104Z"), (1290440, "2026-12-09 10:42:14.104Z"),
           (1290440, "2026-12-09 10:42:14.104Z"), (1290441, "2026-12-09 10:42:16.104Z")]
ARR_QS = "kinds=1&order=arrival"
ARR_HASH = "b71c04d2e9a3f185"      # the filter hash of kinds 1 (api.md#arrival)
ARR_CURSOR = W.cursor([ARRIVED[-1][0], ARRIVAL[-1][0]], ARR_HASH)     # the last row (epoch, full id) and the filter hash
ARR_PAGE = W.cursor([1290436, hid("a0")], ARR_HASH)     # the cursor that asked for this page: the last row of the page before


def arrival_page():
    # the rows come in arrival order (insert epoch, then id); each carries arrived_ms, the time of its epoch (api.md)
    # one kind in the filter: no Kind column
    rows_html = W.table([C("Arrived <code>arrived_ms</code>", "time", k="arrived"), C("<code>created_at</code>", "time", k="created_at"),
                         C("Author", "val"), C("Content", "words", br=True, k=""),
                         C("Level", "val"), C("Id", "val")],
                        [[W.at(arr), when(ts), author_cell(npub1(hid("author " + eid)), None), content_cell(t, lv),
                          d(lv), short_link(eid)] for (eid, ts, k, t, lv), (_, arr) in zip(ARRIVAL, ARRIVED)], size="wide")
    # a page after the first has a way back to the start; the last page keeps its cursor for the next check
    check = W.pager(f"the end of the data at {W.asof()}{SEP}{d(5)} events on this page",
                    f"/events?{ARR_QS}&cursor={ARR_CURSOR}", next_text="Check for new events", first_path=f"/events?{ARR_QS}")
    blk = W.block("list", "Events by arrival",
                  W.say("In the order this installation stored them: the oldest arrival first. History sync adds old "
                        f"events every day, so a {d('created_at')} of {W.day('2023-01-02')} can arrive after one of "
                        "today. A client that follows new data keeps the last cursor and asks again.")
                  # a count of every kind-1 event is over the budget as distinct ids: it reads the statistics table (api.md#counts)
                  + W.say(f'<span title="basis: the statistics table, stats.events">{n(418_204_117)} events of kind {d(1)} seen</span>'
                          f"{SEP}complete to {W.day(S.COMPLETE_TO)}{SEP}"
                          f"<a href=\"/v1/count?kinds=1\"><span class=\"nowrap\">count as JSON</span></a>")
                  + rows_html + check
                  + W.cap(f"The next page is empty until new events arrive; it keeps the same cursor. Asking more often than "
                          f"the write epoch ({q(2, 's')}) gets nothing new. No SQL view walks by arrival: the API reads "
                          "the <code>by_arrival</code> locator."),
                  aside=f"insert epoch, then id{SEP}oldest first",
                  source=W.src([], words="the <code>by_arrival</code> locator", json=f"/v1/events?{ARR_QS}&cursor={ARR_PAGE}"))
    body = (W.title("Events", None, json=f"/v1/events?{ARR_QS}&cursor={ARR_PAGE}", sub=["order: by arrival", "the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form({"kinds": "1"}, order="arrival") + "\n" + blk)
    return W.Page("events-arrival.html", f"/events?{ARR_QS}&cursor=…", "Events by arrival", body, place="Events",
                  json=f"/v1/events?{ARR_QS}&cursor={ARR_PAGE}", cli=f"bigbrotr query '{{\"kinds\":[1]}}' --order arrival --cursor {ARR_PAGE}",
                  state="by arrival, the last page: the link that checks for new events keeps the cursor")


# ---------------------------------------------------------------- over the budget: 422
BROAD_QS = "kinds=1&limit=500&since=1577836800&until=1796083200&%23x=y"


def too_broad_page():
    adds = [("add authors", f"/events?{BROAD_QS}&authors=", "the events key reads one author at a time"),
            ("narrow since/until", "/events?kinds=1&limit=500&since=1793491200&until=1796083200&%23x=y",
             f"one month in place of {q(7, 'years')}"),
            ("use SQL for scans", "/docs", "a <code>bb.*</code> view with a kind and a <code>created_at</code> range "
             "(<code>bigbrotr sql</code>), which has no request budget, only the limits of the reader profile")]
    links = "".join(f"<li>{a(p, W.esc(w))}<span class=\"muted\">{SEP}{why}</span></li>" for w, p, why in adds)
    note = W.notice("err", "Refused: the filter needs more than one request budget",
                    f"The plan would read an estimated {n(1_900_000_000)} rows; the budget is {n(200_000_000)} rows or {q(10, 's')}. "
                    "BigBrotr refuses before it reads: it never returns part of a list as if it were the whole.",
                    f'Narrow it here:</p><ul class="adds">{links}</ul><p>'
                    "Or open the filter above, change it and show the events again.",
                    ways=["bigbrotr query '{\"kinds\":[1],\"authors\":[\"<hex pubkey>\"]}'", "bigbrotr sql"], sr="Refused",
                    last="Nothing was read.")
    body = (W.title("Events", None, json=f"/v1/events?{BROAD_QS}", sub=["the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form({"kinds": "1", "#x": "y", "since": "1577836800", "until": "1796083200", "limit": "500"})
            + "\n" + note
            + "\n" + W.cap(f"HTTP {d(422)} <code>query-too-broad</code>{SEP}estimate {n(1_900_000_000)} rows{SEP}plan "
                           f"{d('tags')}"))
    return W.Page("events-too-broad.html", f"/events?{BROAD_QS}", "Events: filter too broad", body, place="Events",
                  json=f"/v1/events?{BROAD_QS}", status=422,
                  state="422 query-too-broad: the fields to add, as links that add them")


# ---------------------------------------------------------------- a kind that is not collected
def skip_kind_page():
    qs = "kinds=20001"
    note = W.notice("note", f"Kind {d(20001)} is not collected by this installation (level {d('skip')})",
                    f"Its rule is <code>\"20000-29999\" = \"skip\"</code>: the ephemeral kinds. Relays send them, because "
                    "the filter asks for all kinds (NIP-01 has no negation); admission counts and drops them, so none is "
                    f"stored. A list or a count of kind {d(20001)} would say “0 events” where the truth is “not collected”.",
                    f"The levels of this installation are on {a('/about', 'About')}.")
    blk = W.block("list", "Events",
                  W.say(W.unknown("not collected") + f": no count, no table. Kind {d(20001)} is not in the counts and in no "
                        "statistic by kind. The document says so: <code>skipped_kinds</code> is <code>[20001]</code>, "
                        "<code>items</code> is <code>null</code> and <code>missing</code> names it “not collected”; "
                        "<code>/v1/count</code> answers a <code>count</code> of <code>null</code> the same way.")
                  + W.say(f"A filter with other kinds too lists them, and this line stands above the list for kind "
                          f"{d(20001)}, from <code>skipped_kinds</code>."),
                  source=W.src([], json=f"/v1/events?{qs}", words="the level rule of <code>/v1/meta</code>", pg=True))
    body = (W.title("Events", None, json=f"/v1/events?{qs}", sub=["the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form({"kinds": "20001"}) + "\n" + note + "\n" + blk)
    return W.Page("events-skip-kind.html", f"/events?{qs}", "Events: kind not collected", body, place="Events",
                  json=f"/v1/events?{qs}", cli="bigbrotr query '{\"kinds\":[20001]}'",
                  state="a kind with level skip: not collected, never 0 events")


# ---------------------------------------------------------------- a cursor of another filter: 400
def cursor_mismatch_page():
    qs = f"authors={S.NPUB}&kinds=1&since=1793491200&limit=10&cursor={CURSOR}"
    note = W.notice("err", "This cursor belongs to another filter",
                    "The cursor holds the hash of the filter it came from, and this filter has another hash. A page of one "
                    "filter cannot continue another.",
                    f"{a(f'/events?authors={S.NPUB}&kinds=1&since=1793491200&limit=10', 'Start again without the cursor')}.",
                    ways=[f"bigbrotr query '{{\"authors\":[\"{S.PUBKEY}\"],\"kinds\":[1],\"since\":1793491200}}' --limit 10"],
                    sr="Error", last="Nothing was read.")
    body = (W.title("Events", None, json=f"/v1/events?{qs}", sub=["the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form({"authors": S.NPUB, "kinds": "1", "since": "1793491200", "limit": "10"})
            + "\n" + note + "\n" + W.cap(f"HTTP {d(400)} <code>cursor-filter-mismatch</code>{SEP}"
                                          + a(f"/events?authors={S.NPUB}&kinds=1&since=1793491200&limit=10", "the first page of this filter")))
    return W.Page("events-cursor-mismatch.html", f"/events?{qs}", "Events: cursor of another filter", body, place="Events",
                  json=f"/v1/events?{qs}", status=400,
                  cli=f"bigbrotr query '{{\"authors\":[\"{S.PUBKEY}\"],\"kinds\":[1],\"since\":1793491200}}' --limit 10 --cursor {CURSOR}",
                  state="400 cursor-filter-mismatch: a cursor sent with another filter")


# ---------------------------------------------------------------- a withheld kind, an anonymous reader in public mode
# An anonymous reader sees a count of a withheld kind only over all collected relays together, for a UTC day or month
# that has ended. Never per relay, never per author, id, coordinate or tag, never for the running period. A filter
# that names one of them gets the words and no count (web.md#withheld). A token holder sees the detail.
WITHHELD_MONTH = 402_118          # events of kind 4 seen in the last complete month: the number of the kind page
SUB = ["order: newest first", "the fields of a NIP-01 filter", "the URL is the filter"]
# the field and the missing word of the rule are not in api.md yet (web.md#words): the mark of a provisional part
WITHHELD_MARK = W.provisional("anonymous.withheld_kinds", "missing token_required")


def withheld_line(kind, count_words=None):
    """The line of a withheld kind in an event list: the kind and the words, and the count where the rule gives one.
    No row of the kind is drawn."""
    name = KIND_NAME.get(kind, "")
    return W.say(f"{a(f'/kinds/{kind}', f'kind {d(kind)}')}{f' ({name})' if name else ''}: <b>{S.WITHHELD_WORDS}</b>"
                 + (f"{SEP}{count_words}" if count_words else ""))


WITHHELD_WHY = {
    None: "This filter names no relay, author, id, coordinate or tag, and its period has ended, so the count is given.",
    "author": "This filter names an author, so no count is given: a count per author would say who wrote to whom and when, "
              "one request at a time.",
    "relay": "This filter names a relay, so no count is given: the count of a withheld kind is given only over all "
             "collected relays together.",
}


def withheld_words(kinds, names=None):
    """Why a withheld kind has no rows, and why this filter gets a count or none: two paragraphs. names: what the
    filter names that holds the count back (an author, a relay), or None."""
    listed = ", ".join(str(k) for k in kinds)
    return [f"The encrypted and the restricted kinds are withheld, {n(len(S.WITHHELD_KINDS))} kinds "
            "(<code>anonymous.withheld_kinds</code> of <code>/v1/meta</code>). An anonymous reader gets their count over "
            "all collected relays together, for a day or a month that has ended; never per relay, and never per author, "
            f"id, coordinate or tag. No page lists such events. {WITHHELD_WHY[names]}",
            f"The document says so: <code>missing</code> names the part <code>token_required</code>; here the kinds "
            f"held back are <code>[{listed}]</code>. A token holder sees all: {a('/login', 'operator login')}."]


def withheld_note(kinds, names=None):
    return "".join(W.say(x) for x in withheld_words(kinds, names))


def withheld_page():
    """`kinds=4` over a month that has ended, from an anonymous reader: the words and the count of the month, no row,
    and never an empty list."""
    qs = f"kinds=4&since={S.MONTH}-01&until={S.MONTH}-30"
    blk = WITHHELD_MARK + W.block("list", "Events",
                  withheld_line(4, f'<span title="basis: the statistics table, stats.events">{n(WITHHELD_MONTH)} events seen in '
                                   f"{d(S.MONTH)}</span>{SEP}"
                                   f'<a href="/v1/count?{qs}"><span class="nowrap">count as JSON</span></a>')
                  + withheld_note([4])
                  + W.say(f"How much of kind {d(4)} there is, month by month: {a('/kinds/4', 'the page of the kind')}."),
                  source=W.src([], json=f"/v1/events?{qs}", words="<code>anonymous.withheld_kinds</code> of <code>/v1/meta</code>", pg=True))
    body = (W.title("Events", None, json=f"/v1/events?{qs}", sub=SUB)
            + "\n" + filter_form({"kinds": "4", "since": f"{S.MONTH}-01", "until": f"{S.MONTH}-30"}) + "\n" + blk)
    return W.Page("events-withheld.html", f"/events?{qs}", "Events: listed for the operator only", body, place="Events",
                  json=f"/v1/events?{qs}", operator=False, public=True,
                  description=f"Kind 4: {WITHHELD_MONTH:,} events seen in {S.MONTH}, {S.WITHHELD_WORDS}.",
                  state="an anonymous reader, public mode: a withheld kind (kind 4) over a month that has ended: the words and the count, no row")


def withheld_author_page():
    """`authors=<npub>&kinds=4` from an anonymous reader: the same words, with no count and no row."""
    qs = f"authors={S.NPUB}&kinds=4"
    blk = WITHHELD_MARK + W.block("list", "Events",
                  withheld_line(4) + withheld_note([4], "author"),
                  source=W.src([], json=f"/v1/events?{qs}", words="<code>anonymous.withheld_kinds</code> of <code>/v1/meta</code>", pg=True))
    body = (W.title("Events", None, json=f"/v1/events?{qs}", sub=SUB)
            + "\n" + filter_form({"authors": S.NPUB, "kinds": "4"}) + "\n" + blk)
    return W.Page("events-withheld-author.html", f"/events?{qs}", "Events: listed for the operator only", body, place="Events",
                  json=f"/v1/events?{qs}", operator=False, public=True,
                  description=f"Kind 4 of one author: {S.WITHHELD_WORDS}.",
                  state="an anonymous reader, public mode: a withheld kind with an author in the filter: the words, no count, no row")


BAND = "wss://relay.nostr.band"
MIXED_QS = f"kinds=1,4&relay={quote(BAND, safe='')}&since={S.DAY}&until={S.DAY}&limit=10"
MIXED_NOTES = 38_412              # events of kind 1 seen on the relay, created on the last complete day
MIXED = [
    (hid("m1"), 1796771510, 1, "The census round of this morning took 11 minutes. That is new.", "full"),
    (hid("m2"), 1796770903, 1, "gm from the night shift", "full"),
    (hid("m3"), 1796770112, 1, "Anyone else see relay lists with 40 entries? What client writes those?", "full"),
    (hid("m4"), 1796769480, 1, "Reading the NIP-77 notes again. Negentropy is a nice piece of work.", "full"),
    (hid("m5"), 1796768015, 1, "Third relay this week that asks for AUTH on reads. Fine by me.", "full"),
]
MIXED_HASH = "e07a3c5d91b2f468"
assert all(datetime.fromtimestamp(r[1], UTC).strftime("%Y-%m-%d") == S.DAY for r in MIXED)


def withheld_mixed_page():
    """`kinds=1,4` on one relay, from an anonymous reader: the rows of kind 1 stay; kind 4 is one line with the words
    and no count, because the filter names a relay."""
    rows = [[when(ts), kind_cell(k), author_cell(npub1(hid("author " + eid)), None), content_cell(text, lv), d(lv), short_link(eid)]
            for eid, ts, k, text, lv in MIXED]
    tbl = W.table([C("<code>created_at</code>", "time", k="created_at"), C("Kind", "val", r=True), C("Author", "val"),
                   C("Content", "words", br=True, k=""), C("Level", "val"), C("Id", "val")], rows, size="wide")
    cur = W.cursor([MIXED[-1][1], MIXED[-1][0]], MIXED_HASH)
    sql = (f"SELECT id, created_at, kind\nFROM bb.sighting\nWHERE relay_url = '{BAND}' AND kind = 1\n"
           "  AND created_at >= 1796688000 AND created_at < 1796774400\nORDER BY created_at DESC, id ASC\nLIMIT 10;")
    blk = WITHHELD_MARK + W.block("list", "Events",
                  count_line(MIXED_NOTES, "distinct ids, sightings key",
                             count_qs=f"kinds=1&relay={quote(BAND, safe='')}&since={S.DAY}&until={S.DAY}",
                             words=f"events of kind {d(1)} match")
                  + withheld_line(4)
                  + tbl
                  + W.pager(f"events {d(1)} to {d(len(MIXED))} of {n(MIXED_NOTES)}", f"/events?{MIXED_QS}&cursor={cur}", sizes=sizes(MIXED_QS))
                  # the rows are the page: why kind 4 has none, and no count, is one click away
                  + W.how(withheld_words([4], "relay"), title=f"Why no event of kind {d(4)} is listed"),
                  aside=f"newest first{SEP}{d('created_at')} DESC, id ASC",
                  source=W.src(["bb.sighting"], json=f"/v1/events?{MIXED_QS}", sql=sql))
    body = (W.title("Events", None, json=f"/v1/events?{MIXED_QS}", sub=SUB)
            + "\n" + filter_form({"kinds": "1, 4", "relay": BAND, "since": S.DAY, "until": S.DAY, "limit": "10"}) + "\n" + blk)
    return W.Page("events-withheld-mixed.html", f"/events?{MIXED_QS}", "Events", body, place="Events",
                  json=f"/v1/events?{MIXED_QS}", operator=False, public=True,
                  description=f"{MIXED_NOTES:,} events of kind 1 seen on relay.nostr.band, created on {S.DAY}; kind 4 is {S.WITHHELD_WORDS}.",
                  state="an anonymous reader, public mode: a withheld kind and another kind in one filter that names a relay: "
                        "the rows of kind 1, and the line of kind 4 with no count")


def pages():
    return [events_page(), arrival_page(), too_broad_page(), skip_kind_page(), cursor_mismatch_page(), withheld_page(),
            withheld_author_page(), withheld_mixed_page()]
