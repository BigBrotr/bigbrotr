"""Kinds (`/kinds`, `/kinds/{kind}`): the kinds that this installation saw, and the page of one kind: what it is, how
much of it there is, who uses it, where it is held (web.md#kinds). Every page that names a kind links here.

The pages read `/v1/stats/events?kinds=K`, `/v1/stats/replication?kinds=K`, `/v1/stats/delay?kinds=K`, and the
documents of two accepted questions of the statistics plan: the kind registry (q-109: kind, name, defining NIP,
family) and the authors per kind (q-110). Fields provisional for both.

Files: kinds.html (the list), kind.html (kind 30023), kind-skip.html (a kind at level `skip`: not collected),
kind-unnamed.html (a number with no name in the registry), kind-withheld.html (a withheld kind, an anonymous
reader: its counts, and "listed for the operator only" in place of the link to its events).
"""
import sample as S
import web as W
from routes import home as H
from routes import relays as RS
from web import C, SEP, a, d, n, q

PREV = H.PREV
TOTAL = S.COVERAGE_MONTH["events"]
# the kinds of the last complete month, by events: kind, name, defining NIP, family, level here, events of the month,
# events of the month before, keys that signed it. The families add up to the ranked list of the home.
KINDS = [
    (7, "reaction", 25, "Reactions", "lean", 23_904_112, 23_185_366, 184_220),
    (1, "text note", 1, "Notes", "full", 15_120_448, 14_386_726, 212_400),
    (1059, "gift wrap", 59, "Gift wraps", "lean", 3_501_906, 3_540_855, 3_498_004),
    (30078, "application data", 78, "Application data", "full", 3_204_118, 3_150_204, 88_402),
    (3, "follow list", 2, "Profiles and lists", "full", 2_410_118, 2_385_004, 141_820),
    (6, "repost", 18, "Reposts", "full", 2_104_005, 2_052_330, 61_044),
    (10002, "relay list", 65, "Profiles and lists", "full", 1_483_852, 1_470_112, 98_330),
    (9735, "zap receipt", 57, "Zaps", "full", 1_467_963, 1_375_780, 1_204),
    (0, "profile", 1, "Profiles and lists", "full", 1_204_330, 1_182_728, 121_904),
    (4, "encrypted direct message", 4, "Direct messages", "lean", 402_118, 418_330, 61_330),
    (5, "deletion request", 9, "Deletion", "full", 214_330, 209_118, 41_220),
    (16, "generic repost", 18, "Reposts", "full", 100_112, 98_204, 8_812),
    (10000, "mute list", 51, "Profiles and lists", "full", 98_440, 96_204, 31_118),
    (30023, "long-form content", 23, "Long-form", "full", 41_200, 29_900, 9_820),
    (1984, "report", 56, "Moderation", "full", 18_204, 19_330, 2_210),
    (9734, "zap request", 57, "Zaps", "full", 12_040, 11_512, 3_102),
    (39701, None, None, None, "full", 2_204, 1_980, 412),
    (62, "request to vanish", 62, "Deletion", "full", 61, 48, 61),
]
N_KINDS = 412                  # the kinds with an event in the month
assert sum(k[5] for k in KINDS if k[3] == "Reactions") == H.FAMILIES[0][2]
assert sum(k[5] for k in KINDS if k[3] == "Profiles and lists") - 98_440 == H.FAMILIES[2][2]      # the home list: kinds 0, 3 and 10002
assert sum(k[5] for k in KINDS if k[3] == "Reposts") == H.FAMILIES[4][2] and sum(k[5] for k in KINDS if k[3] == "Zaps") == H.FAMILIES[5][2]
FAMILY_SLUG = lambda f: f.lower().replace(" ", "-")      # noqa: E731
LEVEL_WORDS = {"full": "kept", "lean": "kept without content", "meta": "kept without content, tags and signature",
               "skip": "not collected"}
KIND_NAME = {k[0]: k[1] for k in KINDS if k[1]}


def series(now, before, seed):
    """13 months to the last complete month, in the shape of the home's series: a month with low coverage is no
    point of the line."""
    base = [v for v in H.EVENTS13]
    top = base[-1]
    out = []
    for i, v in enumerate(base):
        if v is None:
            out.append(None)
        elif i == len(base) - 1:
            out.append(now)
        elif i == len(base) - 2:
            out.append(before)
        else:
            wobble = 1 + (((seed * 37 + i * 11) % 13) - 6) / 100
            out.append(round(before * (v / base[-2]) * wobble))
    return out


CHARTS = {f"kinds-spark-{k[0]}": {"form": "spark", "data": series(k[5], k[6], k[0])} for k in KINDS if k[5] > 1000}
API = {}


def level_cell(level):
    return f'{d(level)} <span class="unit">{LEVEL_WORDS[level]}</span>'


def kind_cell(kind, name):
    link = a(f"/kinds/{kind}", d(kind))
    return f'{link} <span class="unit">{name}</span>' if name else f'{link} <span class="unit muted">no name in the registry</span>'


def change_cell(now, before):
    return W.change(now / before - 1)


def list_table():
    rows = []
    for kind, name, nip, family, level, ev, prev, keys in KINDS:
        spark = W.chart(f"kinds-spark-{kind}") if f"kinds-spark-{kind}" in CHARTS else '<span class="muted">—</span>'
        rows.append([kind_cell(kind, name),
                     (f'NIP-{nip:02d}' if nip else '<span class="muted">—</span>'),
                     (a(f"/kinds?family={FAMILY_SLUG(family)}", family) if family else '<span class="muted">—</span>'),
                     level_cell(level), n(ev), change_cell(ev, prev), n(keys), spark])
    cols = [C("Kind", "key"), C("NIP", "val", k="NIP"), C("Family", "words", k="family"), C("Level here", "val", k="level here"),
            C(f"Events seen,<br>{d(S.MONTH)}", "num", k=f"events seen, {S.MONTH}"),
            C(f"Change on<br>{d(PREV)}", "val", k=f"change on {PREV}"),
            C("Keys that<br>signed it", "num", k="keys that signed it"),
            C("13 months", "val", k="13 months", cls="spark")]
    return W.table(cols, rows, form="list", size="xl", dense=True, extra_cls="kinds named")


def family_filter(current=None):
    fams = []
    for k in KINDS:
        if k[3] and k[3] not in fams:
            fams.append(k[3])
    return W.filters([("family", [("all", "/kinds", current is None, None)]
                       + [(f, f"/kinds?family={FAMILY_SLUG(f)}", current == f, None) for f in fams])], label="Family")


LIST_JSON = f"/v1/stats/events?period=month&month={S.MONTH}&group=kind"


def list_page():
    sizes = [(50, "/kinds", True), (100, "/kinds?limit=100", False), (500, "/kinds?limit=500", False)]
    head = W.title("Kinds", json=LIST_JSON).replace(
        f'<a class="twin" href="{W.esc(LIST_JSON)}">JSON</a>',
        f'<span class="twin"><a href="{W.esc(LIST_JSON)}">JSON</a>{SEP}<a href="{W.esc(LIST_JSON)}&format=csv">CSV</a></span>')
    body = (head + W.inline([f"{n(N_KINDS)} kinds with an event in {d(S.MONTH)}", "by <code>created_at</code>",
                             f"complete to {W.day(S.COMPLETE_TO)}"], "sub")
            + family_filter()
            + W.provisional("q-109", "q-110")
            + W.block("list", f"The kinds of {d(S.MONTH)}",
                      W.say(f"{n(N_KINDS)} kinds{SEP}sorted by events seen, then kind")
                      + list_table()
                      + W.pager(f"1–{len(KINDS)} of {n(N_KINDS)}", "/kinds?cursor=" + W.cursor([KINDS[-1][5], KINDS[-1][0]], "kinds"), sizes=sizes)
                      + W.how([("Kind, NIP, family", "From the kind registry that ships with the release: the number, its name, the NIP that "
                                                     "defines it and its family. A number that the registry does not hold has no name."),
                               ("Level here", "How much of the kind this installation stores: <code>full</code>, <code>lean</code> "
                                              "(no content), <code>meta</code> (no content, tags or signature). A kind at "
                                              "<code>skip</code> is not collected and has no row."),
                               ("Events seen", "Distinct events of the kind whose <code>created_at</code> falls in the month, "
                                               f"among the relays that covered it ({a('/coverage', 'coverage')})."),
                               ("Keys that signed it", "Keys with an event of the kind in the month. A key is not a person: one "
                                                       "zap server signs many receipts, and every gift wrap has a fresh key.")],
                              title="What the columns count"),
                      aside=f"{n(S.COVERAGE_MONTH['relays_covered'])} of {n(S.COVERAGE_MONTH['relays_collected'])} collected relays covered {d(S.MONTH)}",
                      source=W.src(["bb.kind_day"], json=LIST_JSON,
                                   sql="SELECT kind, name, nip, family, sum(n) AS events\nFROM bb.kind_day\n"
                                       "WHERE day >= '2026-11-01' AND day < '2026-12-01'\nGROUP BY kind, name, nip, family\nORDER BY events DESC;")))
    return W.Page("kinds.html", "/kinds", "Kinds", body, place=None, json=LIST_JSON, operator=False, public=True,
                  cli=f"bigbrotr stats events --period month --month {S.MONTH} --group kind",
                  description=f"{N_KINDS} kinds seen in {S.MONTH}: events, change on the month before and keys, per kind. Data to {S.COMPLETE_TO}.",
                  state="the kinds of the last complete month, by events")


# ---------------------------------------------------------------- one kind
K = next(k for k in KINDS if k[0] == 30023)
MONTHS = [m for m in S.EVENTS_MONTH]                       # 2025-12 to 2026-11
K_EVENTS = dict(zip(["2025-11"] + MONTHS, series(K[5], K[6], 30023)))
K_KEYS = {m: (round(v * 0.238) if v else None) for m, v in K_EVENTS.items()}
K_KEYS[S.MONTH], K_KEYS[PREV] = K[7], 7_402
K_DEC = 13_904                                              # 2026-12 so far, to COMPLETE_TO
HELD = [("wss://relay.damus.io", 31_204), ("wss://nos.lol", 28_118), ("wss://relay.primal.net", 26_904),
        ("wss://relay.nostr.band", 24_330), ("wss://nostr.wine", 9_820), ("wss://relay.snort.social", 6_204),
        ("wss://offchain.pub", 4_118), ("wss://nostr.mom", 2_204), (S.ONION, 1_120), ("wss://nostr.oxtr.dev", 804)]


LOW_MONTHS = {"2025-12": 16_204, "2026-03": 19_330}      # the months with low coverage: a value, drawn hatched


def month_rows():
    rows = []
    for m in MONTHS:
        v = K_EVENTS[m]
        low = S.low_coverage(m)
        rows.append((m, v if v is not None else LOW_MONTHS[m], "low" if low else None, "low coverage" if low else None))
    rows.append((S.MONTH_OPEN, K_DEC, "open", f"so far, to {S.COMPLETE_TO}"))
    return rows


CHARTS["kind-30023-months"] = {
    "form": "hbars", "src": ["bb.kind_day", "bb.coverage_month"], "api": "kind-30023-months", "asof": S.AS_OF,
    "data": {"rows": month_rows(), "what": "Events of kind 30023 per created_at month",
             "above": "events per `created_at` month; hatched: low coverage; outlined: the month so far",
             "tip": "events", "col_label": "Month", "col_value": "Events",
             "more": [("Keys", [K_KEYS[m] or round(K[7] * 0.6) for m in MONTHS] + [3_310])]}}
API["kind-30023-months"] = (f"/v1/stats/events?period=month&kinds=30023&since=2025-12&until={S.MONTH_OPEN}",
                            "SELECT toStartOfMonth(day) AS month, sum(n) AS events\nFROM bb.kind_day\n"
                            "WHERE kind = 30023 AND day >= '2025-12-01'\nGROUP BY month\nORDER BY month;")
CHARTS["kind-spark-events"] = {"form": "spark", "data": series(K[5], K[6], 30023)}
CHARTS["kind-spark-keys"] = {"form": "spark", "data": [None, None] + [K_KEYS[m] for m in MONTHS[1:]]}


def kind_head(kind, name, nip, facts, json):
    ent = str(kind)
    words = [f'<span class="words">{name}</span>' if name else '<span class="words muted">no name in the kind registry of this release</span>']
    if nip:
        words.append(f'<a href="https://github.com/nostr-protocol/nips/blob/master/{nip:02d}.md">NIP-{nip:02d}</a>')
    return (W.crumb([("Kinds", "/kinds")]) + W.title("Kind", ent=ent, json=json, sub=words + facts))


def held_block(kind, rows, total, span=6):
    body = W.ranked(("Relay", "Events", ""), [(W.relay_short(u), n(v), v / total, "") for u, v in rows])
    return W.provisional("the relays of a kind: no document gives them") + W.block("held", f"Where it is held, {d(S.MONTH)}", body
                   + W.cap(f"The ten relays with the most events of the kind. Share: of the {n(total)} events of the kind seen "
                           "in the month; one event can be on many relays."),
                   aside="events seen on each relay", span=span,
                   source=W.src(["bb.relay_kind_month"], json=f"/v1/stats/relays?kinds={kind}&month={S.MONTH}",
                                sql=f"SELECT relay_url, n AS events\nFROM bb.relay_kind_month\nWHERE kind = {kind} AND month = 202611\n"
                                    "ORDER BY events DESC\nLIMIT 10;"))


def how_block(kind, extra=None):
    paras = [f"Events of kind {d(kind)} whose <code>created_at</code> falls in the month: the time that the author signed, "
             "which can be any time. An event counts once, on however many relays it was seen.",
             f"Among the relays that covered the month for this kind ({a('/coverage', 'coverage')}). A month with low "
             "coverage is drawn hatched and has no change against it.",
             "A count of a month can still grow: history sessions bring older events. Another installation collects from "
             "other relays and sees other numbers."]
    return W.how(paras + (extra or []), more=f'The method, per statistic: {a("/about", "About")}.')


def kind_page():
    kind, name, nip, family, level, ev, prev, keys = K
    json = f"/v1/stats/events?period=month&kinds={kind}"
    tiles = W.provisional("q-108", "q-110") + W.tiles([
        dict(label=f"Events seen, {d(S.MONTH)}", num=a(f"/events?kinds={kind}&since=2026-11-01&until=2026-11-30", n(ev)),
             spark="kind-spark-events", lines=[W.change(ev / prev - 1, d(PREV), n(prev)), f"{n(K_DEC)} in {d(S.MONTH_OPEN)}, so far"]),
        dict(label=f"Keys that signed it, {d(S.MONTH)}", num=n(keys), spark="kind-spark-keys",
             lines=[W.change(keys / 7_402 - 1, d(PREV), n(7_402)), f"{n(2_118)} signed it for the first time"]),
        dict(label=f"Relays seen holding one, {d(S.MONTH)}",
             num=a(f"/stats/replication?month={S.MONTH}&kinds={kind}", f'{d(3)}<span class="unit">&nbsp;to&nbsp;</span>{d(5)}'),
             lines=[f"median{SEP}{W.pct(0.224)} on one relay only", f"of {n(ev)} events"]),
        dict(label=f"First live arrival, {d(S.MONTH)}",
             num=a(f"/stats/delay?month={S.MONTH}&kinds={kind}", f'<span class="unit">under&nbsp;</span>{q(2, "s")}'),
             lines=[f"for half of the events{SEP}{W.pct(0.95, 0)} within {q(3, 'min')}", f"of {n(33_118)} events with a live arrival"]),
    ], "The kind in four numbers")
    months = W.block("months", "Events per month", W.chart("kind-30023-months"),
                     aside=f"by <code>created_at</code>{SEP}complete to {W.day(S.COMPLETE_TO)}", span=6)
    latest = W.block("latest", "The events", W.say(
        f"{a(f'/events?kinds={kind}', f'The latest events of kind {kind}')}, newest first, with the count of the filter. "
        f"The events of the month: {a(f'/events?kinds={kind}&since=2026-11-01&until=2026-11-30', n(ev))}."),
        source=W.src(["bb.event"], json=f"/v1/events?kinds={kind}",
                     sql=f"SELECT id, pubkey, created_at\nFROM bb.event\nWHERE kind = {kind} AND created_at >= 1796083200\n"
                         "ORDER BY created_at DESC\nLIMIT 50;"))
    body = (kind_head(kind, name, nip, [f"family {a('/kinds?family=long-form', 'Long-form')}", f"class {d('addressable')}",
                                        f"level {level_cell(level)}"], json)
            + tiles + W.grid(months, held_block(kind, HELD, ev)) + latest + how_block(kind))
    return W.Page("kind.html", f"/kinds/{kind}", f"Kind {kind} · {name}", body, json=[json, f"/v1/stats/replication?kinds={kind}",
                                                                                   f"/v1/stats/delay?kinds={kind}"],
                  operator=False, public=True, cli=f"bigbrotr stats events --period month --kinds {kind}",
                  description=f"{ev:,} events and {keys:,} keys in {S.MONTH}. Data to {S.COMPLETE_TO}.",
                  state="one kind: events and keys per month, where it is held")


def skip_page():
    kind = 20001
    json = f"/v1/stats/events?period=month&kinds={kind}"
    body = (kind_head(kind, None, None, [f"class {d('ephemeral')}", f"level {d('skip')} <span class=\"unit\">not collected</span>"], json)
            + W.notice("note", f"Kind {kind} is not collected by this installation (level <code>skip</code>)",
                       f"The kinds {d('20000')} to {d('29999')} are ephemeral: relays do not store them, and the default "
                       "of this installation does not collect them. So there is no count, no key and no chart of this kind: "
                       "not collected, never 0 events.",
                       f"The levels of every kind: {a('/about', 'About')}.")
            + W.src([], json=json, words="<code>levels</code> of <code>/v1/meta</code>: no view", pg=True))
    return W.Page("kind-skip.html", f"/kinds/{kind}", f"Kind {kind}", body, json=json, operator=False, public=True,
                  description=f"Kind {kind} is not collected by this installation.",
                  state="a kind at level skip: not collected, no chart")


def unnamed_page():
    kind, name, nip, family, level, ev, prev, keys = next(k for k in KINDS if k[0] == 39701)
    json = f"/v1/stats/events?period=month&kinds={kind}"
    figs = W.figs([
        (f"Events seen, {d(S.MONTH)}", a(f"/events?kinds={kind}&since=2026-11-01&until=2026-11-30", n(ev)),
         W.change(ev / prev - 1, d(PREV), n(prev))),
        (f"Keys that signed it, {d(S.MONTH)}", n(keys), "the count of a month"),
        (f"Relays seen holding one, {d(S.MONTH)}", f'{d(1)}<span class="unit">&nbsp;to&nbsp;</span>{d(2)}', f"median{SEP}{W.pct(0.71)} on one relay only"),
    ], "The kind in numbers")
    body = (kind_head(kind, None, None, [f"class {d('addressable')}", f"level {level_cell(level)}"], json)
            + W.provisional("q-109", "q-110") + figs
            + W.say(f"The kind registry of this release holds no name for {d(kind)}: the counts are shown, the name, the NIP "
                    "and the family are not known. The class follows from the number alone (NIP-01).")
            + W.block("latest", "The events", W.say(a(f"/events?kinds={kind}", f"The latest events of kind {kind}") + ", newest first."),
                      source=W.src(["bb.kind_day"], json=json,
                                   sql=f"SELECT toStartOfMonth(day) AS month, sum(n) AS events\nFROM bb.kind_day\nWHERE kind = {kind}\nGROUP BY month\nORDER BY month;"))
            + how_block(kind))
    return W.Page("kind-unnamed.html", f"/kinds/{kind}", f"Kind {kind}", body, json=json, operator=False, public=True,
                  description=f"{ev:,} events and {keys:,} keys in {S.MONTH}. Data to {S.COMPLETE_TO}.",
                  state="a number with no name in the kind registry: the counts, no name")


def withheld_page():
    kind, name, nip, family, level, ev, prev, keys = next(k for k in KINDS if k[0] == 4)
    json = f"/v1/stats/events?period=month&kinds={kind}"
    figs = W.provisional("q-110") + W.figs([
        (f"Events seen, {d(S.MONTH)}", n(ev), W.change(ev / prev - 1, d(PREV), n(prev))),
        (f"Keys that signed it, {d(S.MONTH)}", n(keys), "the count of a month; no key is listed"),
        (f"Relays seen holding one, {d(S.MONTH)}", W.unknown("restricted kind"), "relays serve it only to the keys it names"),
    ], "The kind in numbers")
    body = (kind_head(kind, name, nip, [f"family Direct messages", f"class {d('regular')}", f"level {level_cell(level)}",
                                        "encrypted kind", "restricted kind"], json)
            + figs
            + W.notice("note", f"The events of kind {kind}: {S.WITHHELD_WORDS}",
                       f"Kind {d(kind)} is one of the {n(len(S.WITHHELD_KINDS))} withheld kinds: the encrypted and the "
                       "restricted kinds. An anonymous reader gets their counts over all collected relays together, for a "
                       "day or a month that has ended. Per relay, per author, by id or tag, and for the running month the "
                       "page says these words in place of a count. No page lists such events.",
                       "The ciphertext is not kept (level <code>lean</code>): the id, the time, the tags and the signature "
                       "are. BigBrotr never decrypts.",
                       f"Why: {a('/about', 'About')}.")
            + how_block(kind, ["A restricted kind is in no replication, removal or presence statistic: relays serve it only "
                               "to the keys it names, so its absence cannot be shown."]))
    return W.Page("kind-withheld.html", f"/kinds/{kind}", f"Kind {kind} · {name}", body, json=json, operator=False, public=True,
                  description=f"{ev:,} events and {keys:,} keys in {S.MONTH}. Data to {S.COMPLETE_TO}.",
                  state="a withheld kind, an anonymous reader: the counts; its events are listed for the operator only")


def pages():
    return [list_page(), kind_page(), skip_page(), unnamed_page(), withheld_page()]
