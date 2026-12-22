"""Search (`/search?q=`, v0.9): the box with the grammar of api.md#search, the items of `/v1/events?search=` in the
order of the API, and the state of the text index from `/v1/meta` (web.md#search, web.md#states).

Files: search.html (index ready), search-building.html (503 index-incomplete), search-off.html (index disabled: the
accepted forms of the box), search-over-budget.html (422 query-too-broad), search-empty-query.html (an empty query
is refused), search-no-results.html (the search ran and no stored event matches), go-search.html (free text from
the universal box ends here). The index has three states, disabled, building and ready (api.md#search): in ready
every insert builds the index of its new part, so there is no page for an index that lags.
"""
from urllib.parse import quote_plus

import sample as S
import web as W
from routes import errors as ER
from routes import event as E
from routes import events as EV
from routes import go as GO
from web import C, SEP, a, d, n, q

RELEASE = "0.9.0"
ANALYZER = f'<span class="nowrap">analyzer <code>bigbrotr</code> v{d(1)}</span>'
SCOPE_WORDS = "every stored event of a kind at level <code>full</code>"
# the source of a search: the text index of the events table, through the core; it is not a view, so it has no SQL
SRC_WORDS = "the text index <code>content_text</code> of <code>bigbrotr.events</code> (no view)"
RECIPE = W.doc("api#sql-recipes")
ORDER = ("Order of the API: whole match, then phrase match, then the number of distinct terms, then "
         "<code>created_at</code> DESC, then <code>id</code>.")
CAP_ANON, CAP_TOKEN = 10000, 25000          # the candidates a search ranks at most (api.md#search, start values)
RETRY = 30                                  # Retry-After of a 503 index-incomplete, in seconds
FOUND = 41200000                            # the candidates the index counts for "gm" (search-over-budget)


def path(qtext, extra=""):
    return f"/search?q={quote_plus(qtext)}{extra}"


def api(qtext, extra=""):
    return f"/v1/events?search={quote_plus(qtext)}{extra}"


def cli(qtext):
    return "bigbrotr query '" + '{"search":"' + qtext.replace('"', '\\"') + '"}' + "'"


def box(value="", invalid=None, answer=""):
    """The search field, then the grammar in four lines: what the person can type and what the index does with it.
    A refused query marks the field; its answer (the HTTP line) comes right under the field note, before the grammar."""
    v = f' value="{W.esc(value)}"' if value else ""
    inv = ' aria-invalid="true" aria-describedby="s-err"' if invalid else ""
    err = f'<p class="field-note" id="s-err">{W.mark("err")}<span>{invalid}</span></p>' if invalid else ""
    grammar = W.marks([
        ("·", [f"Terms are joined by AND: <code>relay overlap</code> finds events that hold both."]),
        ("·", ["<code>\"…\"</code> is a phrase: <code>\"relay overlap\"</code> finds the two words next to each other, "
               "in this order. A word that gives more than one token is a phrase too: <code>e-mail</code>, "
               "<code>比特币</code>."]),
        ("·", ["An unknown <code>key:value</code> token is ignored. An empty query is refused."]),
        ("·", [f"The {ANALYZER}: Unicode NFKC, then lower case. A token is a run of letters, marks and digits; each "
               "Han, Hiragana or Katakana character and each emoji is a token of its own. No stemming and no stop "
               "words: <code>relays</code> does not find <code>relay</code>."]),
    ])
    return (f'<form class="ubox search" action="/search" role="search" aria-label="Search the content of events"><label class="sr" for="s-q">Words to search in the '
            f'content of events</label><input class="field" id="s-q" name="q" type="search"{v}{inv} '
            f'placeholder="Words or a “phrase”" spellcheck="false" autocomplete="off">'
            f'<button class="btn primary">Search</button></form>{err}{answer}'
            f'<details class="grammar"><summary>What the box takes</summary>{grammar}</details>')


def index_line(state):
    """The state of the text index, as /v1/meta gives it: surfaces.search (disabled, building or ready) and
    search_analyzer (null while disabled). One line for every page, so two pages never say it two ways."""
    lens, words = {
        "ready": (W.lens("check_status", "ok", "ready"), f"{ANALYZER}{SEP}{SCOPE_WORDS}"),
        "building": (W.lens("verdict", "warn", "building"), ANALYZER),
        "disabled": (W.lens("check_status", "skip", "disabled"), "no text index on this installation"),
    }[state]
    return (f'<p class="index-state"><span class="k">text index</span> {lens}{SEP}{words}'
            f'{SEP}<a href="/v1/meta"><code>/v1/meta</code></a></p>')


def head(value="", invalid=None, answer=""):
    return (W.title("Search", sub=["NIP-50 text search over the content of the stored events"])
            + box(value, invalid, answer))


# ---------------------------------------------------------------- the results of "relay overlap"
QTEXT = "relay overlap"
OTHER = [(S.npub_of("tamsin")[0], "tamsin"), (S.npub_of("search-anon")[0], None), (S.npub_of("orchid")[0], "orchid")]
ROWS = [
    # id, created_at, kind, content, author (npub, name), its rank key (whole match, phrase match, distinct terms).
    # The two versions of the article are the ones of the event pages (event-address.html, event-replaced.html).
    (E.ADDR_ID, int(E.ADDR_CREATED.timestamp()), 30023,
     "# Relay overlap, November 2026 · This month I counted, for each note of kind 1, how many of the collected relays served it.",
     (S.NPUB, S.NAME), (0, 1, 2)),
    (S.EID, S.CREATED_AT, 1,
     "Ran the relay overlap numbers again on last month. Most notes are on five relays or fewer, and the three largest relays hold about half of them.",
     (S.NPUB, S.NAME), (0, 1, 2)),
    (EV.hid("s-tamsin"), 1795812004, 1,
     "relay overlap is the wrong question if half the relays refuse reads. Ask what a reader can get back.", OTHER[0],
     (0, 1, 2)),
    (E.OLD_ID, int(E.OLD_CREATED.timestamp()), 30023,
     "# Relay overlap, November 2026 (draft) · This month I counted, for each note of kind 1, how many relays served it.",
     (S.NPUB, S.NAME), (0, 1, 2)),
    (EV.hid("s-anon"), 1796630511, 1,
     "The overlap between my paid relay and the big free one is almost total. So what does the paid relay give me? A relay that answers.",
     OTHER[1], (0, 0, 2)),
    (EV.hid("s-orchid"), 1795001876, 1,
     "Overlap of my follows' notes across relays: 3 relays hold nearly all of them. My relay list had 9.", OTHER[2],
     (0, 0, 2)),
]
# the rows are in the order of the API: the rank key down, then created_at down, then id
assert ROWS == sorted(ROWS, key=lambda r: (tuple(-x for x in r[5]), -r[1], r[0]))
# the cursor of the next page: the sort key of the last row and the hash of the filter (api.md#pages)
CURSOR = W.cursor([*ROWS[-1][5], ROWS[-1][1], ROWS[-1][0]], f"search={QTEXT}")
MATCHING = 214              # matching of the answer: the candidates that pass the phrase check (api.md#search)


def match_cell(key):
    """match of the item: {phrase, terms}, the first keys of the ranking (api.md#search)."""
    _, phrase, terms = key
    return (f'{d("phrase") + SEP if phrase else ""}{n(terms)} <span class="unit">terms</span>')


def results_table(rows):
    cols = [C("<code>created_at</code>", "time", k="created_at"), C("Kind", "val", r=True), C("Author", "val"),
            C("Content", "words", br=True, k=""), C("Match <code>match</code>", "words", k="match"), C("Id", "val")]
    out = []
    for eid, ts, kind, text, (npub, name), key in rows:     # table() adds the kind name to a Kind cell
        out.append([EV.when(ts), d(kind), EV.author_cell(npub, name), EV.content_cell(text, "full"),
                    match_cell(key), EV.short_link(eid)])
    return W.table(cols, out, size="wide")


SCOPE = ("Search reads the content of the events this installation stored, from the relays it collects. Content not "
         "kept (level <code>lean</code> or <code>meta</code>) is not searched. The whole candidate set is ranked before "
         "the first page: no page re-ranks a recent part.")


def results_block(qtext, rows, pager_next=None):
    body = (results_table(rows)
            + W.pager(f"results {d(1)} to {d(len(rows))} of {n(MATCHING)}{SEP}plan {d('search')}",
                      path(qtext, f"&cursor={CURSOR}") if pager_next else None)
            + W.cap(ORDER) + W.cap(SCOPE))
    return W.block("results", "Results", body, aside="in the order of the API",
                   source=W.src([], json=api(qtext), words=SRC_WORDS))


def ready_page(file="search.html", qtext=QTEXT, state="index ready: the items of /v1/events?search= in the API's order"):
    body = head(qtext) + index_line("ready") + results_block(qtext, ROWS, pager_next=True)
    return W.Page(file, path(qtext), f"Search: {qtext}", body, json=api(qtext), cli=cli(qtext), state=state)


def http_line(status, typ, *more):
    """The answer of a refusal, under its notice, in the form of every state page: HTTP <status> <type> · …"""
    return W.cap(f"HTTP {d(status)} <code>{typ}</code>" + "".join(f"{SEP}{m}" for m in more))


def recipe_link():
    return a(RECIPE, '<span class="nowrap">SQL recipe 10</span>')     # the name of a recipe never parts


BUILT = 41                                  # the progress of the build, in the detail of the 503 (api.md#problems)


def building_page():
    body = (head(QTEXT)
            + index_line("building")
            + W.notice("warn", f"Text index building ({q(BUILT, '%')})",
                       f"The search for <code>{W.esc(QTEXT)}</code> did not run: an index that is not complete would "
                       "return part of the matches as if they were all of them. This is not “no results”.",
                       f"Try again in {q(RETRY, 's')} (the answer carries <code>Retry-After: {RETRY}</code>). Until the "
                       f"index is ready, a substring search over content runs in SQL: {recipe_link()}, always with a "
                       "kind and a time range.",
                       ways=[cli(QTEXT), "bigbrotr sql"])
            + http_line(503, "index-incomplete", f"<code>Retry-After: {RETRY}</code>")
            + ER.problem({"type": "/docs/problems#index-incomplete", "title": "The text index is not complete",
                          "status": 503, "detail": f"text index building ({BUILT} %)",
                          "fix": ["wait for Retry-After"]}))
    return W.Page("search-building.html", path(QTEXT), "Search: index building", body, json=api(QTEXT), status=503,
                  cli=cli(QTEXT), state=f"503 index-incomplete: the index is building ({BUILT} %), the search did not run, never “no results”")


def off_page():
    rows = [[f, w, t] for f, w, t in GO.FORMS]        # the columns of the same table on go-forms.html
    tbl = W.table([C("Form", "words"), C("What it is", "words"), C("Opens", "words", br=True)], rows, size="mid")
    body = (W.title("Search", sub=["NIP-50 text search over the content of the stored events"])
            + index_line("disabled")
            + W.notice("note", "Search off",
                       "This installation keeps no text index (<code>[search] enabled = false</code>), so no search runs "
                       "here. The box at the top opens an event, an author, a relay or a kind by its identifier, in the forms below.",
                       f"A substring search over content runs in SQL: {recipe_link()}, always with a kind and a time "
                       "range.",
                       ways=["[search] enabled = true", "bigbrotr config check", "bigbrotr config env",
                             "docker compose up -d", "docker compose restart maintain"],
                       last="Then the <code>maintain</code> role builds the text index in the background; until it "
                            "is ready this page says “text index building” with its progress.")
            + W.block("forms", "The forms the box takes", tbl, aside="<code>nsec1…</code> is refused, never stored",
                      source=W.src([], json="/v1/meta",
                                   words="<code>surfaces.search</code> of <code>/v1/meta</code>, read from the engine")))
    return W.Page("search-off.html", "/search", "Search off", body, json="/v1/meta",
                  state="search disabled: “search off” and the accepted forms of the box")


def over_budget_page():
    qtext, more = "gm", "gm coffee"
    body = (head(qtext)
            + index_line("ready")
            + W.notice("err", "Refused: the query has too many candidates",
                       f"The index counts {W.big(FOUND)} candidates for the term <code>gm</code>; a search ranks at most "
                       f"{q(CAP_TOKEN, 'candidates')} for a token holder ({n(CAP_ANON)} anonymous). Search ranks the "
                       "whole candidate set or nothing: it never shows the most recent part as if it were the top.",
                       f"Add a term or a phrase, so that fewer events hold all of them: "
                       f"{a(path(more), f'<code>{more}</code>')}. For counts of a word over a period, SQL has no request "
                       f"budget: {recipe_link()}.",
                       ways=[cli(more), "bigbrotr sql"], sr="Refused", last="Nothing was ranked.")
            + http_line(422, "query-too-broad", f"<code>estimate.candidates</code> {n(FOUND)}",
                        f"<code>budget.max_candidates</code> {n(CAP_TOKEN)}", f"plan {d('search')}")
            + ER.problem({"type": "/docs/problems#query-too-broad",
                          "title": "The query has too many candidates", "status": 422,
                          "detail": f"the index counts {FOUND:,} candidates; the cap is {CAP_TOKEN:,}",
                          "estimate": {"candidates": FOUND, "plan": "search"},
                          "budget": {"max_candidates": CAP_TOKEN},
                          "fix": ["add a term or a phrase", "use SQL for scans"]}))
    return W.Page("search-over-budget.html", path(qtext), "Search: query too broad", body, json=api(qtext), status=422,
                  state="422 query-too-broad: over the candidate cap of a token holder, no partial list")


def empty_query_page():
    # the field note is the error; its answer follows it, before the grammar (the form of login-refused: no JSON block)
    body = (head("", invalid="Type at least one word. An empty query is refused.",
                 answer=http_line(422, "search-unavailable", "<code>errors[]</code> names <code>search</code>"))
            + index_line("ready"))
    return W.Page("search-empty-query.html", "/search?q=", "Search: empty query", body, json=api(""), status=422,
                  state="422 search-unavailable: a query that gives no token, refused, with the field marked")


def no_results_page():
    qtext = "\"outbox relay\" negentropy"
    loose = qtext.replace('"', "")              # the same words with no phrase
    body = (head(qtext)
            + index_line("ready")
            + W.block("results", "Results",
                      W.lede("<b>No stored event matches.</b> None holds the phrase <code>\"outbox relay\"</code> "
                             "together with the term <code>negentropy</code>.")
                      + W.marks([
                          ("·", [f"Searched: the content of the events stored here, from the {n(S.COLLECTED)} relays this "
                                 f"installation collects, at level <code>full</code>."]),
                          ("·", [f"Not searched: content not kept (levels <code>lean</code> and <code>meta</code>), and "
                                 "events that no collected relay gave this installation."]),
                          ("·", ["The analyzer does no stemming: <code>relays</code> and <code>relay</code> are two "
                                 f"terms. Fewer terms, or no phrase, find more: {a(path(loose), f'<code>{loose}</code>')}."])]),
                      source=W.src([], json=api(qtext), words=SRC_WORDS)))
    return W.Page("search-no-results.html", path(qtext), "Search: no results", body, json=api(qtext), cli=cli(qtext),
                  state="the search ran and no stored event matches: what was searched")


def go_search_page():
    # after the 303 the page cannot know where the words came from (web.md#home), so it is the search page as it is
    return ready_page("go-search.html", QTEXT, "the same page as search.html, reached by 303 from /go: free text "
                                               "from the universal box")


def pages():
    return [ready_page(), building_page(), off_page(), over_budget_page(), empty_query_page(), no_results_page(),
            go_search_page()]
