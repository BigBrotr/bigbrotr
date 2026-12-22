"""Event list (`/events?…`): a form with the NIP-01 filter fields and the order, a table of events, a "next page"
link with the cursor, and the count with its basis (web.md#events, api.md#res-events, api.md#query-encoding).

Files: events.html (an author's notes, newest first), events-arrival.html (by arrival, the last page: "check for
new events"), events-too-broad.html (422 query-too-broad: the fields to add, as links), events-skip-kind.html
(a kind that this installation does not collect).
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


def content_cell(text, level):
    if level != "full":
        return W.unknown("content not kept")        # the Level column says which level
    if not text:                                   # a relay list or a deletion request: the data is in the tags
        return '<span class="muted">empty: the data is in the tags</span>'
    cut = text if len(text) <= 140 else text[:138].rsplit(" ", 1)[0] + " …"
    # content from strangers: mono, as on the event page; a dot in it is their character, not our separator
    return f'<span class="stranger" data-check-skip="record dots">{W.esc(cut)}</span>'


def kind_cell(kind):
    return f"{d(kind)} <span class=\"unit\">{KIND_NAME.get(kind, '')}</span>"     # the name in the text face, as in the facts


# marks shown beside the level: HTTP lists marked events with their marks (api.md#res-events)
MARKS = {DEL_ID: "deleted", OLD_ID: "replaced"}


def events_table(rows, with_author=True):
    cols = [C("<code>created_at</code>", "time", k="created_at"), C("Kind", "val", r=True), C("Content", "words", br=True, k="")]
    if with_author:
        cols.insert(2, C("Author", "val"))
    cols += [C("Level", "val"), C("Id", "val")]
    out = []
    for eid, ts, kind, text, level in rows:
        cells = [when(ts), kind_cell(kind)]
        if with_author:
            cells.append(author_cell())
        mark = f'{SEP}<span class="muted">marked</span> {d(MARKS[eid])}' if eid in MARKS else ""
        cells += [content_cell(text, level), d(level) + mark, short_link(eid)]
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
        W.field("addresses", "By address", v.get("addresses", ""), "naddr1, kind:pubkey:d"),
        W.field("authors", "By author", v.get("authors", ""), "hex, npub1, nprofile1", wide=True),
        W.field("kinds", "Of kind", v.get("kinds", ""), "1, 30023"),
        W.field(tag, "With tag value", v.get(tag, ""), "one value"),
        W.field("since", "Created from", v.get("since", ""), "seconds"),
        W.field("until", "Created before", v.get("until", ""), "seconds"),
        W.field("relay", "Seen on relay", v.get("relay", ""), "wss://…"),
        W.field("limit", "Rows per page", v.get("limit", ""), "100, max 500"),
        order_field(order),
    ]
    # web.md#events: the URL is the filter. The fields fold into one line that names the active filter, so the list is
    # in the first screen at every width; no script opens it.
    active = [f'<span class="nowrap"><code>{W.esc(k)}</code> ' + d(f"{val[:17]}…{val[-7:]}" if len(val) > 40 else val.replace(", ", ",\u00a0")) + "</span>"
              for k, val in v.items()]      # a key never parts from its value
    active.append(f'<span class="nowrap"><code>order</code> {d(order)}</span>')
    summary = "Filter: " + SEP.join(active)
    return (f'<details class="filters"><summary>{summary}</summary>'
            + W.form("/events", fields, "Show events") + "</details>")


def count_line(count, basis, extra="", count_qs=None):
    js = f"{SEP}<a href=\"/v1/count?{W.esc(count_qs)}\"><span class=\"nowrap\">count as JSON</span></a>" if count_qs else ""
    return W.say(f"{n(count)} events match{SEP}<span class=\"nowrap\"><span class=\"muted\">basis</span> {d(basis)}</span>{SEP}exact{extra}{js}")


def src_events(qs, sql):
    return W.src(["bb.events_of(author, kinds)"], json=f"/v1/events?{qs}", sql=sql)


def events_page():
    sql = (f"SELECT id, kind, created_at, level, content\nFROM bb.events_of(author = '{S.PUBKEY}', kinds = [1, 30023])\n"
           "WHERE created_at >= 1793491200\nORDER BY created_at DESC, id ASC\nLIMIT 10;")
    blk = W.block("list", "Events",
                  count_line(64, "distinct ids, events key",
                             f"{SEP}created from {W.at('2026-11-01 00:00:00Z')}",
                             count_qs=f"authors={S.NPUB}&kinds=1,30023&since=1793491200")
                  + events_table(ROWS[:10])
                  + W.pager(f"events {d(1)} to {d(10)} of {n(64)}{SEP}newest first{SEP}plan {d('events_key')}",
                            f"/events?{QS}&cursor={CURSOR}"),
                  aside=f"newest first{SEP}{d('created_at')} DESC, id ASC",
                  source=src_events(QS, sql))
    body = (W.title("Events", None, json=f"/v1/events?{QS}",
                    sub=["order: newest first", "the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form(FILTER) + "\n" + blk)
    return W.Page("events.html", f"/events?{QS}", "Events", body, place="Events", json=f"/v1/events?{QS}",
                  cli=QUERY,
                  state="a token holder: an author's notes and articles, newest first")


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
    rows_html = W.table([C("Arrived <code>arrived_ms</code>", "time", k="arrived"), C("<code>created_at</code>", "time", k="created_at"),
                         C("Kind", "val", r=True), C("Author", "val"), C("Content", "words", br=True, k=""),
                         C("Level", "val"), C("Id", "val")],
                        [[W.at(arr), when(ts), kind_cell(k), author_cell(npub1(hid("author " + eid)), None), content_cell(t, lv),
                          d(lv), short_link(eid)] for (eid, ts, k, t, lv), (_, arr) in zip(ARRIVAL, ARRIVED)], size="wide")
    check = (f'<div class="pager"><span>the end of the data at {W.asof()}{SEP}{d(5)} events on this page{SEP}plan '
             f'{d("arrival")}</span><a class="btn" href="/events?{ARR_QS}&amp;cursor={ARR_CURSOR}">Check for new events '
             f'{W.signs.use("arrow-right")}</a></div>')
    blk = W.block("list", "Events by arrival",
                  W.say("In the order this installation stored them: the oldest arrival first. History sync adds old "
                        f"events every day, so a {d('created_at')} of {W.day('2023-01-02')} can arrive after one of "
                        "today. A client that follows new data keeps the last cursor and asks again.")
                  # a count of every kind-1 event is over the budget as distinct ids: it reads the statistics table (api.md#counts)
                  + W.say(f"{n(418_204_117)} events of kind {d(1)} stored{SEP}<span class=\"nowrap\"><span class=\"muted\">basis</span> "
                          f"{d('stats.events')}</span>{SEP}complete to {W.day(S.COMPLETE_TO)}{SEP}"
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
                    f"The plan would read about {q('1.9', 'billion')} rows; the budget is {q('200', 'M')} rows or {q(10, 's')}. "
                    "BigBrotr refuses before it reads: it never returns part of a list as if it were the whole.",
                    f'Narrow it here:</p><ul class="adds">{links}</ul><p>'
                    "Or open the filter above, change it and show the events again.",
                    ways=["bigbrotr query '{\"kinds\":[1],\"authors\":[\"<hex pubkey>\"]}'", "bigbrotr sql"], sr="Refused",
                    last="Nothing was read.")
    body = (W.title("Events", None, json=f"/v1/events?{BROAD_QS}", sub=["the fields of a NIP-01 filter", "the URL is the filter"])
            + "\n" + filter_form({"kinds": "1", "#x": "y", "since": "1577836800", "until": "1796083200", "limit": "500"})
            + "\n" + note
            + "\n" + W.cap(f"HTTP {d(422)} <code>query-too-broad</code>{SEP}estimate {q('1,900,000,000', 'rows')}{SEP}plan "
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
                    f"The levels of this installation are on the {a('/about', 'about page')}.")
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
            + "\n" + note + "\n" + W.cap(f"HTTP {d(400)} <code>cursor-filter-mismatch</code>"))
    return W.Page("events-cursor-mismatch.html", f"/events?{qs}", "Events: cursor of another filter", body, place="Events",
                  json=f"/v1/events?{qs}", status=400,
                  cli=f"bigbrotr query '{{\"authors\":[\"{S.PUBKEY}\"],\"kinds\":[1],\"since\":1793491200}}' --limit 10 --cursor {CURSOR}",
                  state="400 cursor-filter-mismatch: a cursor sent with another filter")


def pages():
    return [events_page(), arrival_page(), too_broad_page(), skip_kind_page(), cursor_mismatch_page()]
