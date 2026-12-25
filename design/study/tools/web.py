"""The components of the web interface, drawn once: the templates that `serve` will have.

Every product page in design/study/product/ is made from these functions (tools/pages/), so a component has one
form on every page and a page cannot drift from another. A function returns HTML; the values it gets are already
formatted for people (fmt.py), or it formats them itself.

The page skeleton: the night bar (the mark, the places, the universal box), the context line (version,
configuration hash, "data as of", the verdict for a token holder), the title line, the blocks, the footer
(the JSON twin of the page and its CLI command). build.py adds the head and the sheet of signs.

A table is made from a template of columns (table()): each column says what its cells hold, so a cell of words
keeps the measure, a value stays on one line, a number aligns right, and a table of things becomes a list in a
narrow block with the column names as labels.
"""
import html
import re
from dataclasses import dataclass, field as dc_field

import fmt
import names
import sample as S
import signs

NB = "&nbsp;"
SEP = "&nbsp;· "          # the dot that parts two things never starts a line


def esc(s):
    return html.escape(str(s), quote=True)


def code(s):
    """`x` becomes <code>x</code>; the rest is escaped."""
    parts = str(s).split("`")
    return "".join(f"<code>{esc(p)}</code>" if i % 2 else esc(p) for i, p in enumerate(parts))


# ---------------------------------------------------------------- values
# An instant says UTC and never Z (a visitor does not know Z). The words " UTC" stand after the mono value, in the
# text face; a column of instants says UTC once, in its head (table()).
UTC_MARK = '<span class="unit utc">&nbsp;UTC</span>'
TIME_Z = re.compile(r"(?:\d{4}-\d{2}-\d{2} )?\d{1,2}:\d{2}(?::\d{2}(?:\.\d+)?)?Z")


def d(v):
    """A stored or measured value in the mono face; it never breaks. An instant written with Z (as the API has it)
    is printed in the form of the pages: 10:41:04 UTC."""
    if isinstance(v, str) and TIME_Z.fullmatch(v):
        return at(v)
    return f'<span class="d">{v}</span>'


def n(v):
    """An exact count."""
    return d(fmt.count(v)) if isinstance(v, int) else d(v)


def q(v, unit):
    """A value and its unit: the digits mono, the unit in the text face."""
    if isinstance(v, int):
        v = fmt.count(v)
    return fmt.quantity(v, unit)


def big(v):
    """A rounded count for people: 24.2 M, then 1.28 billion, on every page (G stands only with bytes). The exact
    value is in the title."""
    if v >= 1e9:
        s, u = f"{v / 1e9:.2f}", "billion"
    elif v >= 1e6:
        s, u = f"{v / 1e6:.1f}", "M"
    else:
        return n(v)
    return f'<span class="q" title="{fmt.count(v)}">{s}<span class="unit">{NB}{u}</span></span>'


def pct(ratio, places=1):
    """A share (web.md#conventions): one decimal; above 0 and under 0.1 % two significant digits, so it never reads as
    zero (0.00026 %, 0.030 %); 0 is 0 %. places=0: a gauge read against whole limits."""
    v = ratio * 100
    if v == 0:
        return q("0", "%")
    if 0 < v < 0.1 and places:
        return q(f"{v:.{1 - int(f'{v:e}'.split('e')[1])}f}", "%")
    return q(f"{v:.{places}f}", "%")


def day(s):
    return f'<span class="d nowrap">{s}</span>'


def at(s):
    """An instant: 2026-11-28 14:03:11 UTC, or 14:03 UTC for a time of the day of the page. It is written with
    the seconds or the milliseconds that were measured, and it says UTC, never Z. A date alone is a day."""
    s = s.removesuffix("Z")
    date, _, time = s.partition(" ")
    if time:
        return f'<span class="d"><span class="nowrap">{date}</span> {time}</span>{UTC_MARK}'
    return f'<span class="d nowrap">{date}</span>{UTC_MARK}' if ":" in date else day(date)


def asof(dt=None):
    """The one form of "as of": to the minute, in UTC."""
    return at(f"{dt or S.AS_OF:%Y-%m-%d %H:%M}")


def ident(v):
    """An id in full: one line when it fits, else two lines of 32."""
    if len(v) == 64:
        return f'<span class="id64"><span>{v[:32]}</span><span>{v[32:]}</span></span>'
    return fmt.ident(v)


def short(v):
    """An id where it is not the subject: 9d2d…f06b (web.md#conventions: short hex, copy gives the full id)."""
    return f'<span class="d" title="{esc(v)}">{esc(v[:4])}…{esc(v[-4:])}</span>'


def relay(url, path=None):
    """A relay address in full, as a link to its page."""
    scheme, _, host = url.partition("://")
    rest = fmt.relay(url).split("<wbr>", 1)[1] if len(host) > 36 else esc(host)
    return f'<a class="url" href="{href(path or relay_path(url))}"><span>{esc(scheme)}://</span><span class="h">{rest}</span></a>'


def relay_short(url, head=14, tail=12):
    """A relay address that may be cut in the middle (web.md#relay-list): a host over 36 characters keeps its first
    and last characters around "…"; the full address is in the title and in the link."""
    scheme, _, host = url.partition("://")
    if len(host) <= 36:
        return relay(url)
    cut = f"{host[:head]}…{host[-tail:]}"
    return (f'<a class="url" href="{href(relay_path(url))}" title="{esc(url)}"><span>{esc(scheme)}://</span>'
            f'<span class="h">{esc(cut)}</span></a>')


def relay_path(url):
    scheme, _, rest = url.partition("://")
    return f"/relays/{scheme}/{rest}"


def href(path):
    """A link to a route opens the drawn page of that route in the specimen: the exact route, else the route with its
    first parameter (a sub-view such as ?view=checks), else its path; any other route keeps its path."""
    base = path.split("#")[0].split("?")[0]
    first = path.split("#")[0].split("&")[0]
    return S.DRAWN.get(path) or S.DRAWN.get(first) or S.DRAWN.get(base) or path


def a(path, text):
    return f'<a href="{esc(href(path))}">{text}</a>'


# ---------------------------------------------------------------- states
LENS_LISTS = names.LISTS


def lens(lst, value, word=None, words=False):
    """A value of a closed list with its lens. The colour is on the lens; the word stays in ink."""
    cls = names.state_of(lst, value)
    w = " w" if words else ""
    if cls == "nolens":
        return f'<span class="state nolens{w}">{word or esc(value)}</span>'
    return f'<span class="state {cls}{w}">{hold(signs.state_sign(cls), word or esc(value)) if words else signs.state_sign(cls) + (word or esc(value))}</span>'


def unknown(words):
    """A value that is not known: the dotted lens and the words, never a zero."""
    return f'<span class="state unknown w">{hold(signs.state_sign("unknown"), words)}</span>'


def hold(sign, words):
    """A lens holds to the first word after it: the two never part at the end of a line."""
    m = re.match(r"((?:<[^>]+>)*[^\s<]+(?:</[^>]+>)?)(.*)", words, re.S)
    first = m.group(1) if m else ""
    opened = len(re.findall(r"<(?!/)[a-z][^>]*>", first)) - len(re.findall(r"<(?:br|wbr|img)\b[^>]*>", first))
    if not m or opened != len(re.findall(r"</[a-z]+>", first)):
        return sign + words                     # the first word is inside a longer element: no hold
    return f'<span class="nowrap">{sign}{first}</span>{m.group(2)}'


def mark(kind, sr=None):
    name = {"ok": "mark-ok", "warn": "mark-warn", "err": "mark-err"}[kind]
    return signs.use(name, kind) + (f'<span class="sr">{sr}</span>' if sr else "")


# ---------------------------------------------------------------- parts of a page
MONTHS = ("January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December")


def month(m, year=True):
    """A month in words, as a person reads it: "November 2026"."""
    y, k = m.split("-")
    return MONTHS[int(k) - 1] + (f' <span class="d">{y}</span>' if year else "")


def info(iid, of, text):
    """What a number is, in one or two short sentences, behind the "i" of a title: a popover of the browser."""
    return (f'<button type="button" class="info" popovertarget="i-{iid}" aria-label="What is this: {esc(of)}">i</button>'
            f'<div class="pop" id="i-{iid}" popover><p>{text}</p></div>')


def headline(value, words, change=None, also=()):
    """The answer of a page: one large number, what it is of, its change; under it two smaller numbers at most.
    also: (number, words)."""
    out = (f'<p class="ans"><b class="ans-n">{value}</b> <span class="ans-w">{words}</span>'
           + (f' <span class="ans-c">{change}</span>' if change else "") + "</p>")
    if also:
        out += '<p class="also">' + "".join(f"<span><b>{v}</b> {w}</span>" for v, w in also) + "</p>"
    return out


def choices(*groups):
    """The row over a chart that changes what it shows. groups: (name, [(words, path, is here)])."""
    return ('<div class="choices">' + "".join(
        f'<nav aria-label="{name}">' + "".join(f'<a href="{esc(href(path))}"{" aria-current=\"true\"" if here else ""}>{words}</a>'
                                               for words, path, here in values) + "</nav>" for name, values in groups) + "</div>")


def closed(pid, name, body, aside=None):
    """One closed part of a long page: its name opens it, and so does a link to its id, which is inside."""
    return (f'<details class="part"><summary><h3>{name}</h3></summary><div id="{pid}">'
            + (cap(aside) if aside else "") + body + "</div></details>")


def title(kind, ent=None, sub=None, info=None):
    """The title line: the kind of thing in words, then its id in mono, and its "i"."""
    e = f' <span class="ent">{ent}</span>' if ent else ""
    out = f'<div class="title">\n  <h1>{kind}{e}</h1>{info or ""}\n</div>'
    if sub:
        out += "\n" + inline(sub, "sub")
    return out


def inline(items, cls=""):
    """A line of short facts: "kind 1 · level full · id recomputed"."""
    c = f' class="inline {cls}"' if cls else ' class="inline"'
    return f"<ul{c}>" + "".join(f"<li>{i}</li>" for i in items) + "</ul>"


def lede(text):
    return f'<p class="lede">{text}</p>'


def say(text):
    return f'<p class="say">{text}</p>'


def cap(text):
    return f'<p class="cap">{text}</p>'


def more(text):
    return f'<p class="more">{text}</p>'


def figs(items, label="In short", source=None):
    """Up to four figures: (label, number, sub). source: its source line, for the closed part at the end."""
    cells = []
    for lab, num, sub in items:
        unk = " unk" if num.startswith(("<span class=\"state unknown", "<span class=\"state none")) else ""   # words, not a number
        num = num.replace('</span> <span class="unit">', '</span><span class="unit">&nbsp;')   # the space in the small unit
        cells.append(f'<div><p class="fig-label">{lab}</p><p class="fig-num{unk}">{num}</p>'
                     + (f'<p class="fig-sub">{sub}</p>' if sub else "") + "</div>")
    k = f" n{len(items)}" if len(items) < 4 else ""
    out = f'<div class="figs{k}" role="group" aria-label="{esc(label)}">' + "".join(cells) + "</div>"   # a group, not a landmark
    return out + (source or "")


def change(share, period=None, before=None):
    """The change line: the sign in ink, the percent, "on", the period before and its value, so the percent can be
    checked. No colour: more is not good or bad here. share: now over before, less 1 (0.04 is +4.0 %). With no
    period (a column whose head names it): the sign and the percent."""
    up = share >= 0
    sign = signs.use("arrow-up" if up else "arrow-down", "ink") + f'<span class="sr">{"up" if up else "down"} </span>'
    tail = f' on {period} <span class="nowrap">({before})</span>' if period else ""
    return f'<span class="chg">{sign}{pct(abs(share))}{tail}</span>'


def change_none(period, before, why="low coverage"):
    """The line of a change that is not printed: one of the two months is flagged low coverage, so the difference is
    mostly the collector. The value of the period before stands with the flag, and no percent."""
    return f'{period}: {before}, {a("/coverage", why)}'


def tiles(items, label="The headline numbers"):
    """Tiles: a figure with its change line and its periods as small columns (the home, a statistics page, a kind page).
    items: dicts with label, num, lines (up to two lines under the number: the change, then one more), spark (the
    name of the small chart), flag (words beside the number, as "low coverage")."""
    cells = []
    for t in items:
        num = t["num"].replace('</span> <span class="unit">', '</span><span class="unit">&nbsp;')
        flag = f'<span class="flag-w">{t["flag"]}</span>' if t.get("flag") else ""
        sp = f'<div class="chart">{chart(t["spark"])}</div>' if t.get("spark") else ""
        lines = "".join(f'<p class="fig-sub">{x}</p>' for x in t.get("lines", []))
        cells.append(f'<div><p class="fig-label">{t["label"]}</p><p class="fig-num">{num}{flag}</p>{lines}{sp}</div>')
    k = f" n{len(items)}" if len(items) != 4 else ""            # six tiles: two rows of three; fewer than four: one row
    return f'<div class="figs tiles{k}" role="group" aria-label="{esc(label)}">' + "".join(cells) + "</div>"


def ranked(head, rows, rest=None, size=""):
    """A ranked list: the position and the name, the value, the share with a bar, the change or the position before.
    head: (name, value, change) column heads. rows: (name, value, share, change); rest: the same for the last row,
    "others", which has no position. The bar of the largest share fills its cell."""
    top = max(r[2] for r in rows)
    def bar(share):
        return (f'<svg class="ch ch-rankbar" width="100%" height="8" aria-hidden="true">'
                f'<rect x="0" y="0" width="{share / top * 100:.2f}%" height="8" class="bar"/></svg>')
    body = [[f'<span class="pos d">{i}</span> {nm}', v, pct(sh), bar(sh), ch or ""] for i, (nm, v, sh, ch) in enumerate(rows, 1)]
    if rest:
        nm, v, sh, ch = rest
        body.append([f'<span class="pos"></span> {nm}', v, pct(sh), bar(sh), ch or ""])
    cols = [C(head[0]), C(head[1], "num", r=True, k=""), C("Share", "num"), C("", cls="barc hide-n", k=""), C(head[2])]
    return table(cols, body, form="list", size=size, extra_cls="ranked")


def entries(items):
    """The entry points of the home: a row of links, each "Place: what it is for"."""
    links = "".join(f'<a href="{esc(href(path))}"><b>{place}</b>{(": " + words) if words else ""} {signs.use("arrow-right")}</a>'
                    for place, words, path in items)
    return f'<nav class="entries" aria-label="Where to go">{links}</nav>'


def crumb(items):
    """Where the page is, in one line over its title: "Statistics › Spread and dependence". items: (words, path)."""
    return ('<nav class="back" aria-label="Where this page is">'
            + " › ".join(f'<a href="{esc(href(path))}">{words}</a>' for words, path in items) + "</nav>")


def factsheet(groups):
    """The fact sheet of a thing: groups of facts, each a name and its lines. Built from dl.facts: the name of the
    group is the key, its lines are the value. groups: (name, [line, ...]); a line is words with its values."""
    out = ['<dl class="facts sheet">']
    for name, rows in groups:
        out.append(f'<dt>{name}</dt><dd class="w"><ul>' + "".join(f"<li>{r}</li>" for r in rows) + "</ul></dd>")
    return "".join(out) + "</dl>"


def session(sid):
    """A session is written "session 81388120": the number as stored, no sign and no separators."""
    return d(str(sid).replace("#", "").replace(",", ""))


def provisional(*questions):
    """The mark of a part whose document is an accepted question of the statistics plan and is not in api.md yet:
    an HTML comment in front of the part, <!-- fields provisional: q-108 -->. A reader of the page does not see it;
    the builder of the page does."""
    return f"<!-- fields provisional: {', '.join(questions)} -->"


def presets(items, label="Ready filters"):
    """Preset links: a row of links above the filters, each a filter that a reader would not build alone. On a phone
    it is one row that scrolls. items: (words, path)."""
    links = "".join(f'<a href="{esc(href(path))}">{words}</a>' for words, path in items)
    return f'<nav class="presets" aria-label="{esc(label)}" data-scroll-row>{links}</nav>'


def fold(summary, body, cls="", open_=False):
    """A disclosure under a block: one line that opens (details.fold of base.css). body: HTML."""
    return (f'<details class="fold{(" " + cls) if cls else ""}"{" open" if open_ else ""}><summary>{summary}</summary>'
            f'<div class="fold-b">{body}</div></details>')


def how(paras, title="How it is counted", more=None):
    """"How it is counted": the definition, the time axis, what is left out, why two installations differ. One click
    away, closed: it is read once by the reader who needs it. paras: sentences, or (term, words) pairs, which make
    a list of definitions ("What the columns count"). more: a last line with a link to the method."""
    if paras and isinstance(paras[0], tuple):
        body = "<dl>" + "".join(f"<dt>{k}</dt><dd>{v}</dd>" for k, v in paras) + "</dl>"
    else:
        body = "".join(f"<p>{x}</p>" for x in paras)
    return fold(title, body + (f'<p class="more">{more}</p>' if more else ""), cls="how")


def use_numbers(cite_text, link=None, link_note=None, json=None, csv=None, sql=None, sql_doc=None, cli=None, bid="use"):
    """"Use these numbers": the cite line (one click selects it), the permalink with the cut or the sentence of a
    table that keeps only its last state, the files, the SQL, the command. The block of a statistics page that a
    researcher scrolls to."""
    groups = cite_text.split(" · ")
    groups = [g + " ·" if i < len(groups) - 1 else g for i, g in enumerate(groups)]
    line = " ".join(f'<span class="nowrap">{esc(g)}</span>' if len(g) <= 34 else unbroken(esc(g)) for g in groups)
    rows = [("Cite", f'<p class="cite-s"><code>{line}</code></p><span class="note">One click selects the whole line.</span>')]
    if link:
        rows.append(("Link", f'<a href="{esc(link)}"><code>{wbr(link)}</code></a>'
                             + (f'<span class="note">{link_note}</span>' if link_note else "")))
    elif link_note:
        rows.append(("Link", f'<span class="say">{link_note}</span>'))
    files = ([f'<a href="{esc(json)}">JSON</a>'] if json else []) + ([f'<a href="{esc(csv)}">CSV</a>'] if csv else [])
    if files:
        rows.append(("Files", SEP.join(files)))
    if sql_doc:
        rows.append(("SQL", f'<a href="{doc(sql_doc)}">the recipe in the documentation</a>'))
    elif sql:
        rows.append(("SQL", f'<details><summary>the query</summary><pre class="code"><code>{esc(sql)}</code></pre></details>'))
    if cli:
        rows.append(("Terminal", f'<code class="cmd">{unbroken(esc(cli))}</code>'))
    body = '<dl class="facts use">' + "".join(f'<dt>{k}</dt><dd class="w">{v}</dd>' for k, v in rows) + "</dl>"
    return block(bid, "Use these numbers", body)


def presence_meter(served, announced, absent, unknown, label=None):
    """The presence meter of an event: four parts in the forms of the lens. Served solid, announced half, absent
    outline, unknown hatch. It shows at once how much is unknown; the counts stand in the line over it."""
    total = served + announced + absent + unknown
    label = label or (f"Of {total:,} collected relays: served {served:,}, announced {announced:,}, absent {absent:,}, "
                      f"unknown {unknown:,}")
    return meter([(served, "ok", f"served by {served:,}"), (announced, "open", f"announced by {announced:,}"),
                  (absent, "none", f"absent at the last check on {absent:,}"), (unknown, "unknown", f"unknown on {unknown:,}")],
                 label, cls="presence")


def tick(name, value, words, checked=False):
    """A box to tick in a table row, with its label (the relay it names): a field of a GET form, so it needs no
    script. The label is the target: 24 px at least."""
    return (f'<label class="tick"><input type="checkbox" name="{esc(name)}" value="{esc(value)}"{" checked" if checked else ""}>'
            f'<span class="sr">{words}</span></label>')


def compare(heads, groups, label="Compared"):
    """The compare table: one column per thing, one row per fact, the rows in named groups; the first column stays
    while the table scrolls. heads: the cells of the head row after the first. groups: (name, [(fact, [cell, ...])])."""
    out = [f'<div class="scroll-x" tabindex="0"><table class="tbl dense cmp" aria-label="{esc(label)}"><thead><tr><th>Fact</th>'
           + "".join(f"<th>{h}</th>" for h in heads) + "</tr></thead>"]
    for name, rows in groups:
        out.append(f'<tbody><tr class="grp"><th scope="rowgroup" colspan="{len(heads) + 1}">{name}</th></tr>')
        for fact, cells in rows:
            out.append(f'<tr><th scope="row">{fact}</th>' + "".join(f"<td>{c}</td>" for c in cells) + "</tr>")
        out.append("</tbody>")
    return "".join(out) + "</table></div>"


def answer(lines, source=None, label="The answer in short"):
    """The lines of answer under a title: what the page says first, in sentences (the event page has three; the relay
    page one; the author page three)."""
    return (f'<section class="answer" aria-label="{esc(label)}">' + "".join(f"<p>{x}</p>" for x in lines)
            + (source or "") + "</section>")


def facts(rows, cls=""):
    """A list of facts: (key, value[, note]). A value of words is marked with words=True by a 4th item."""
    out = [f'<dl class="facts{(" " + cls) if cls else ""}">']
    for r in rows:
        k, v = r[0], r[1]
        note = r[2] if len(r) > 2 else None
        w = len(r) > 3 and r[3]
        out.append(f"<dt>{k}</dt><dd{' class=\"w\"' if w else ''}>{v}"
                   + (f'<span class="note">{note}</span>' if note else "") + "</dd>")
    out.append("</dl>")
    return "".join(out)


def src(views, json=None, sql=None, when=None, pg=False, words=None, sql_doc=None):
    """The source line of a block: the view · as of · JSON · SQL. A block read from PostgreSQL says "no SQL";
    a block with no twin says "no JSON". A query too long for the line (sql_doc) links its text in the
    documentation of the release; a disclosure always holds a statement, never only a comment."""
    # a view name is a value (mono); words that describe a source are text (a space and no call)
    parts = [f'<span class="w">{esc(v)}</span>' if " " in v and "(" not in v else f"<span>{esc(v)}</span>" for v in views]
    if words:
        parts.append(f'<span class="w">{words}</span>')
    parts.append(f"<span>as of {when or asof()}</span>")
    twin = [f'<a href="{esc(json)}">JSON</a>' if json else '<span class="w">no JSON</span>']
    if sql_doc:
        twin.append(f'<a href="{doc(sql_doc)}">SQL</a>')
    elif sql:
        twin.append(f"<details><summary>SQL</summary><pre>{esc(sql)}</pre></details>")
    elif pg or views or words:              # a block that names a source and has no query says so
        twin.append('<span class="w">no SQL</span>')
    parts.append(f'<span class="twins">{"".join(twin)}</span>')    # JSON and SQL never part at the end of a line
    return '<div class="src">' + "".join(parts) + "</div>"


def csv(path):
    """The line of a list that comes as a file too, for the closed part at the end of the page."""
    return f'<div class="src"><span class="w">as CSV</span><a href="{esc(path)}"><code>{wbr(path)}</code></a></div>'


def block(bid, head, body, aside=None, source=None, span=None, h=2):
    """A block: one ink rule, a head (a name and a short aside), the content, the source line."""
    c = f" c-{span}" if span else ""
    asd = f'<span class="aside">{aside}</span>' if aside else ""
    return (f'<section class="block{c}" id="{bid}" aria-labelledby="h-{bid}">\n'
            f'  <div class="head"><h{h} id="h-{bid}">{head}</h{h}>{asd}</div>\n'
            f"  {body}\n" + (f"  {source}\n" if source else "") + "</section>")


def grid(*blocks, cls=""):
    return f'<div class="grid{(" " + cls) if cls else ""}">\n' + "\n".join(b for b in blocks if b) + "\n</div>"


def group(gid, head, intro, *blocks):
    return (f'<section class="group" id="{gid}" aria-labelledby="h-{gid}">\n  <h2 id="h-{gid}">{head}</h2>\n'
            + (f"  <p>{intro}</p>\n" if intro else "") + grid(*blocks) + "\n</section>")


def notice(kind, lead, *paras, ways=None, sr=None, last=None):
    """A notice: a warning, an error or a good result starts with its mark; a plain note has none."""
    m = ""
    if kind in ("warn", "err", "ok"):
        m = mark(kind) .replace('class="sign ', 'class="mark sign ', 1) + f'<span class="sr">{sr or {"warn": "Warning", "err": "Error", "ok": "Done"}[kind]}: </span>'
    body = f"<p><b>{lead}</b></p>" + "".join(f"<p>{p}</p>" for p in paras)
    if ways:
        # a line of the configuration file is not a command: it says where it goes
        body += '<p class="ways">Ways forward:' + "".join(
            (f'<code><span class="w">in bigbrotr.toml:</span> {esc(w)}</code>' if w.startswith("[") else f"<code>{esc(w)}</code>")
            for w in ways) + "</p>"
    if last:                                   # the state it leaves ends the notice (SPEC rule 7)
        body += f"<p>{last}</p>"
    k = f" {kind}" if kind != "note" else ""
    return f'<div class="notice{k}">{m}<div>{body}</div></div>'


def marks(items):
    """A list of marks: (sign html, lines of words). The first-start checks, the alerts."""
    out = ['<ul class="marks">']
    for sign, lines in items:
        ps = "".join(f"<p{' class=\"why\"' if i else ''}>{l}</p>" for i, l in enumerate(lines))
        out.append(f'<li><span class="m">{sign}</span><div>{ps}</div></li>')
    out.append("</ul>")
    return "".join(out)


def filters(rows, label="Filters"):
    """Filters are links; the current one is selected. rows: (name, [(text, path, current, count)])."""
    # a set of choices, not running text: the measure of a line does not apply
    out = [f'<dl class="filters" aria-label="{esc(label)}" data-check-skip="measure">']
    for name, links in rows:
        out.append(f"<dt>{name}</dt><dd>")
        for text, path, current, count in links:
            cur = ' aria-current="true"' if current else ""
            cnt = f'<span class="d">{fmt.count(count) if isinstance(count, int) else count}</span>' if count is not None else ""
            # a value of a closed list is a stored value, mono as in the tables; "all" and words stay in the text face
            shown = f'<span class="fv">{text}</span>' if re.fullmatch(r"[a-z][a-z0-9_]*", text) and text != "all" else text
            out.append(f'<a href="{esc(href(path))}"{cur}>{shown}{cnt}</a>')
        out.append("</dd>")
    out.append("</dl>")
    return "".join(out)


def pager(left, next_path=None, prev_path=None, next_text="Next page", first_path=None, sizes=None):
    """Pages by cursor, never by number. first_path: on every page after the first, "First page": a reader who opens a
    shared link to a later page has a way back to the start. sizes: the page sizes as links, (rows, path, current)."""
    r = ""
    if sizes:
        r += ('<span class="sizes">' + SEP.join(
            f'<a href="{esc(path)}"{" aria-current=\"true\"" if cur else ""}>{d(rows)}</a>' for rows, path, cur in sizes) + " rows</span>")
    if first_path:
        r += f'<a class="btn" href="{esc(first_path)}">First page</a>'
    if next_path:
        r += f'<a class="btn" href="{esc(next_path)}">{next_text} {signs.use("arrow-right")}</a>'
    return f'<div class="pager"><span>{left}</span>' + (f'<span class="pager-r">{r}</span>' if r else "") + "</div>"


def tabs(items, label="Views"):
    """Sub-views of one thing, each a URL: (text, path, current, count). label: the name of the landmark; a page with
    two rows of tabs names each (the tabs of Relays, the views of the list)."""
    out = [f'<nav class="tabs" aria-label="{esc(label)}">']
    for text, path, current, count in items:
        cur = ' aria-current="page"' if current else ""
        cnt = f'<span class="d">{count}</span>' if count is not None else ""
        out.append(f'<a href="{esc(href(path))}"{cur}>{text}{cnt}</a>')
    out.append("</nav>")
    return "".join(out)


def meter(parts, label, cls=""):
    """The one meter (base.css): parts (value, class, title). The share of a part is in its classes (fmt.share_cls):
    the page holds no style attribute. A part of 0 is not drawn."""
    total = sum(v for v, _, _ in parts)
    bar = "".join(f'<i class="{(c + " " + fmt.share_cls(v, total)).strip()}" title="{esc(t)}"></i>' for v, c, t in parts if v)
    return f'<div class="meter{(" " + cls) if cls else ""}" role="img" aria-label="{esc(label)}">{bar}</div>'


def chart(name):
    """The place of a chart: tools/charts.py draws it, as the server will."""
    return f"<!-- chart:{name} --><!-- /chart:{name} -->"


def unbroken(text):
    """A command or a cite string that breaks only at a plain space: a flag keeps its value ("--period month"),
    a date keeps its hyphens, a dot never starts a line. A token longer than 30 characters (an id, a URL) may break
    anywhere, so it fits a phone."""
    # "bigbrotr stats arrival-spread": the program and its command stay on one line
    tokens = re.findall(r"(?<!\S)bigbrotr (?:stats )?[^\s·\x00-]\S*|--\S+ (?!--)[^\s·]+|\S+ ·|\S+", text)
    def long(tok):                     # an address kind:pubkey:d breaks after its colons, never inside a part
        parts = tok.split(":")
        if len(parts) == 3 and len(parts[1]) == 64:
            k = parts[1]                   # the key may break once, in the middle, on a phone
            return (f'<span class="nowrap">{parts[0]}:</span><wbr><span class="nowrap">{k[:32]}</span><wbr>'
                    f'<span class="nowrap">{k[32:]}:</span><wbr>{parts[2]}')
        if tok.startswith("--") and " " in tok:   # a flag with a long value: the flag stays whole, the value may break
            flag, val = tok.split(" ", 1)
            return f'<span class="nowrap">{flag}</span> {val}'
        return tok
    return " ".join(f'<span class="nowrap">{tok}</span>' if len(tok) <= 30 or tok.startswith("bigbrotr ") else long(tok)
                    for tok in tokens)


# What a template finds wrong while it builds a page; build.py --check reports each one.
PROBLEMS = []
# A cell that is only a number (with its unit): its column is "num", right-aligned, so the digits line up.
DEC_CELL = re.compile(r"[\d,]+(?:\.(\d+))?(?: ([^\d\s]+))?")      # a number, its decimals, its unit
NUMBER_CELL = re.compile(r"[−+-]?(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?(?:\s?(?:%|ms|s|h|d|GB|MB|TB|M|k))?")

def kind_words(v):
    """A Kind cell: the number in mono and its name in the text face, wherever a table shows a kind."""
    bare = re.sub(r"<[^>]+>", "", str(v)).strip()
    if bare.isdigit() and int(bare) in S.KIND_NAME:
        core = v if "<" in str(v) else d(int(bare))
        return f'{core} <span class="unit">{S.KIND_NAME[int(bare)]}</span>'
    return v


# The version in a text made before its page (a cite string): render() puts the version of the page in its place,
# so a page and its cite can never name two versions.
VERSION_MARK = "\x00version\x00"


# The documentation site of the page's release (api.md: the binary serves only /docs and /docs/problems; the
# rest of the documentation, the statistics and the SQL recipes, is on the site of the release).
DOCS_MARK = "\x00docs\x00"


def doc(path):
    """The address of a part of the documentation of this page's release: doc("statistics#relay-reach")."""
    return f"https://bigbrotr.com/docs/{DOCS_MARK}/{path}"


def cite(text):
    """The "cite this" line: the cite string of the document, printed unchanged. A click selects it whole, so
    it copies with no script. A line breaks only at a plain space: a flag keeps its value ("--period month"), a
    date keeps its hyphens, a dot never starts a line; the copied text keeps its plain spaces."""
    # a short part ("cut ins ≤ 2026-12-08 ·", "schema 9 ·") stays on one line with its dot; a long one breaks as a command
    groups = text.split(" · ")
    groups = [g + " ·" if i < len(groups) - 1 else g for i, g in enumerate(groups)]
    body = " ".join(f'<span class="nowrap">{esc(g)}</span>' if len(g) <= 34 else unbroken(esc(g)) for g in groups)
    return (f'<div class="cite"><p class="cite-h">Cite this</p><p class="cite-s"><code>{body}</code></p>'
            '<p class="cap">One click selects the whole line.</p></div>')


def field(name, label, value="", placeholder="", hint=None, wide=False, mono=True, invalid=None, typ="text"):
    """A field of a form that only reads (GET): its name is the parameter of the API."""
    v = f' value="{esc(value)}"' if value else ""
    ph = f' placeholder="{esc(placeholder)}"' if placeholder else ""
    inv = ' aria-invalid="true"' if invalid else ""
    note = f'<p class="hint" id="h-{name}">{hint}</p>' if hint else ""
    if invalid:
        note = f'<p class="field-note" id="h-{name}">{mark("err")}<span>{invalid}</span></p>'
    desc = f' aria-describedby="h-{name}"' if note else ""      # a screen reader reads the hint with the field
    return (f'<div class="f{" wide" if wide else ""}"><label for="f-{name}">{label} <code>{esc(name)}</code></label>'
            f'<input class="field{"" if mono else " t"}" id="f-{name}" name="{esc(name)}" type="{typ}"{v}{ph}{inv}{desc} spellcheck="false" autocomplete="off">{note}</div>')


def form(action, fields, submit, method="get", extra=""):
    m = f' method="{method}"' if method != "get" else ""
    return (f'<form class="form" action="{esc(action)}"{m}>' + "".join(fields)
            + f'<div class="f go"><button class="btn primary">{submit}</button>{extra}</div></form>')


BOX_WORDS = "Event id, npub, relay, kind or #hashtag"      # the placeholder of the box, in the bar and on the home


def ubox(value="", disabled=None, big=True, label=None):
    """The universal box: any identifier goes to its page (GET /go?q=). label: its words, shown over the field
    (the home); a page that has the box under its own title keeps the label for a screen reader."""
    dis = " disabled" if disabled else ""
    v = f' value="{esc(value)}"' if value else ""
    note = f'<p class="hint">{disabled}</p>' if disabled else ""
    lab = (f'<label class="ubox-l" for="go-q">{label}</label>' if label else '<label class="sr" for="go-q">An identifier to open</label>')
    return ((lab if label else "") + '<form class="ubox" action="/go" role="search" aria-label="Open from this page">' + ("" if label else lab)
            + f'<input class="field" id="go-q" name="q" type="search"{v}{dis} placeholder="{BOX_WORDS}" spellcheck="false" autocomplete="off">'
            f'<button class="btn primary"{dis}>Go</button></form>{note}')


# ---------------------------------------------------------------- the table template
@dataclass
class C:
    """A column of a table template.

    kind: key (the first column: it names the row), val (a stored value, one line), num (a number, right),
          state (a lens and a word), words (text about the record: it wraps and keeps the measure),
          time (an absolute time, one line).
    k:    the label of the cell when the table is read as a list (default: the head in lower case).
    r:    in the list form, the cell goes right on the first line.
    br:   in the list form, the cell starts a new line.
    """
    head: str
    kind: str = "val"
    k: str = None
    r: bool = False
    br: bool = False
    cls: str = ""


def table(cols, rows, form="list", size="", dense=False, caption=None, extra_cls=""):
    """A table from a template.

    form="list":    a table of things. In a block narrower than the table needs it becomes a list: each row a
                    group, the first cell its name, the other cells with their labels. size "" (up to five short
                    columns, a list under 480 px), "mid" (under 620 px) or "wide" (under 960 px), "xl" (under 1,080 px) or "xxl" (under 1,100 px: the relay list with one more column, its cells closer).
    form="compare": a table that compares numbers across columns. It keeps its columns and scrolls inside its own
                    box, which says so; its first column stays.
    form="plain":   a small table of two or three columns that fits every width.
    rows: lists of cell HTML; a row may be a dict {"cells": [...], "id": "...", "sel": True, "cls": "..."}.
    """
    # a column of instants says UTC once, in its head: its cells are the values alone (2026-11-28 14:03:11.412)
    def cells_of_col(i):
        return [(r.get("cells") if isinstance(r, dict) else r) for r in rows]
    instant = re.compile(r'<span class="d[^>]*>(?:(?!</td>).)*?</span>' + re.escape(UTC_MARK), re.S)
    utc = set()
    for i, c in enumerate(cols):
        held = [r[i] for r in cells_of_col(i) if r and i < len(r) and UTC_MARK in str(r[i])]
        if held and all(instant.fullmatch(str(v).strip()) for v in held):
            utc.add(i)
    if utc:
        cols = [C(**{**c.__dict__, "head": c.head if "UTC" in c.head else f'{c.head} <span class="unit">(UTC)</span>'})
                if i in utc else c for i, c in enumerate(cols)]

        def bare(r):
            return [str(v).replace(UTC_MARK, "") if i in utc else v for i, v in enumerate(r)]
        rows = [({**r, "cells": bare(r["cells"])} if r.get("cells") else r) if isinstance(r, dict) else bare(r) for r in rows]
    head = []
    for c in cols:
        num = " class=\"num\"" if c.kind == "num" else ""
        # a link in a head (a sort): in the list form the head is hidden, so the link leaves the tab order there and
        # its words stay for a screen reader (.sort-t); the line .lonly above the table holds the link
        twin = (f'<span class="sort-t">{re.sub(r"<a [^>]*>|</a>", "", c.head)}</span>' if "<a " in c.head else "")
        head.append(f"<th{num}>{c.head}{twin}</th>")
    body = []
    named = any(re.sub("<[^>]+>", " ", c.head).strip().lower() == "name" for c in cols)   # a Name column says the kind
    for row in rows:
        attrs = ""
        if isinstance(row, dict):
            if row.get("id"):
                attrs += f' id="{esc(row["id"])}"'
            cl = (row.get("cls", "") + (" sel" if row.get("sel") else "")).strip()
            if cl:
                attrs += f' class="{cl}"'
            if row.get("span"):
                body.append(f'<tr{attrs}><td colspan="{len(cols)}" class="{row.get("tdcls", "hatch")}">{row["span"]}</td></tr>')
                continue
            row = row["cells"]
        cells = []
        for i, (c, v) in enumerate(zip(cols, row)):
            if re.sub("<[^>]+>", " ", c.head).strip().lower() == "kind" and not named:
                v = kind_words(v)
            cl = []
            if c.kind == "num":
                cl.append("num")
            if c.kind == "words":
                cl.append("w")
            if c.kind == "state":
                pass
            if form == "list":
                if i == 0:
                    cl.append("lead")
                if c.r:
                    cl.append("r")
                if c.br:
                    cl.append("br")
            if c.cls:
                cl.append(c.cls)
            label = ""
            if form == "list" and i > 0 and (not c.r or c.k) and c.k != "":   # k="": no label; a right cell has one only by k
                label = f' data-k="{esc((c.k + (" (UTC)" if i in utc and "UTC" not in c.k else "")) if c.k is not None else re.sub("<[^>]+>", "", c.head).lower().replace("(utc)", "(UTC)"))}"'
            content = f'<span class="say">{v}</span>' if c.kind == "words" and v else v
            ca = f' class="{" ".join(cl)}"' if cl else ""
            cells.append(f"<td{ca}{label}>{content}</td>")
        body.append(f"<tr{attrs}>" + "".join(cells) + "</tr>")
    for i, c in enumerate(cols):
        cells_of = [r.get("cells") if isinstance(r, dict) else r for r in rows]
        texts = [re.sub(r"<[^>]+>|&nbsp;|\u00a0", " ", r[i]).strip() for r in cells_of if r and i < len(r)]
        texts = [t for t in texts if t]
        ident = re.sub("<[^>]+>", " ", c.head).strip().lower() in ("kind", "round", "session", "run")   # a name, not a quantity
        if re.sub("<[^>]+>", " ", c.head).strip().lower() == "kind" and any(x.isdigit() and int(x) not in S.KIND_NAME for x in texts):
            PROBLEMS.append("a kind with no name: add it to sample.KIND_NAME (a Kind cell is the number and its name)")
        if i > 0 and c.kind == "val" and not ident and len(texts) > 1 and all(NUMBER_CELL.fullmatch(re.sub(r"\s+", " ", t)) for t in texts):
            PROBLEMS.append(f"the column {re.sub('<[^>]+>', ' ', c.head).strip()!r} holds only numbers: make it num, right-aligned")
        # one form per column: values of one unit and one size have the same decimals, so the points line up
        # (three significant figures, as 26.2 MB over 244 MB, keep a form: their integer parts differ)
        if c.kind == "num":
            forms = {}
            for t in texts:
                m = DEC_CELL.fullmatch(re.sub(r"\s+", " ", t))
                # a share above 0 and under 0.1 % has two significant figures (the share rule of web.md): its own form
                if m and m.group(0).split(" ")[0] != "0" and not ((m.group(2) or "") == "%" and t.startswith("0.0")):
                    whole = m.group(0).split(" ")[0].split(".")[0].replace(",", "")
                    forms.setdefault((m.group(2) or "", len(whole)), set()).add(len(m.group(1) or ""))
            if any(len(v) > 1 for v in forms.values()):
                PROBLEMS.append(f"the column {re.sub('<[^>]+>', ' ', c.head).strip()!r} mixes decimals in one unit: one form per column")
    # a link in a column head (a sort) is hidden with the head in the list form: a line above the table holds it there
    sorts = [re.sub(r"<br>", " ", re.sub(r"<span[^>]*>|</span>", "", c.head)) for c in cols if "<a " in c.head]
    lonly = (f'<p class="lonly ls-{size}">Sort by: {", ".join(sorts)}</p>' if sorts and form == "list" else "")
    cls = ["tbl"]
    if len(cols) <= 3 and form != "compare" and "own" not in extra_cls:
        cls.append("own")                   # two or three columns keep their own width (SPEC, layout)
    if form == "list":
        cls.append("rows")
        if size:
            cls.append(size)
    if dense:
        cls.append("dense")
    if extra_cls:
        cls.append(extra_cls)
    capt = f"<caption>{caption}</caption>" if caption else ""
    t = (f'<table class="{" ".join(cls)}">{capt}<thead><tr>' + "".join(head) + "</tr></thead><tbody>"
         + "".join(body) + "</tbody></table>")
    if form == "compare":
        return f'<div class="scroll-x" tabindex="0">{t}</div>'
    return lonly + t


def cursor(key, fhash):
    """A page cursor (api.md#pages): base64url with no padding of {"k": the sort key of the last row, "f": the filter
    hash}. The filter hash is 16 lower-case hex characters (the first 8 bytes of BLAKE3 over the canonical JSON of the
    filter): fhash is either those 16 characters or the filter in words, whose hash the specimen makes up from it."""
    import base64
    import hashlib
    import json
    if not re.fullmatch(r"[0-9a-f]{16}", fhash):
        fhash = hashlib.blake2b(fhash.encode(), digest_size=8).hexdigest()
    raw = json.dumps({"k": key, "f": fhash}, separators=(",", ":")).encode()
    return base64.urlsafe_b64encode(raw).decode().rstrip("=")


def hatch_row(words):
    """A period that is not recorded: one row over every column, the hatch is its ground."""
    return {"cls": "unrec", "span": f'<span class="on-hatch">{words}</span>'}


# ---------------------------------------------------------------- a key in a table or a list
def key_cell(npub, name=False):
    """A key: the one cut of an npub (17 + 7 characters, the whole one in its title), linked to its author page; with
    name, its profile name or "no profile stored". The name is content of the record: mono, as the h1 of the author
    page. "no profile stored" is words about the record: the text face."""
    short = a(f"/authors/{npub}", f'<span class="d" title="{npub}">{npub[:17]}…{npub[-7:]}</span>')
    if name is False:
        return short
    return short + " " + (f'<span class="d">{esc(name)}</span>' if name
                          else '<span class="words muted">no profile stored</span>')


# ---------------------------------------------------------------- the page
# Every reader: Relays, Events, Statistics, Coverage, About, and from v0.10 Rank. A token holder also: Status, Config.
# About is the fixed place that says whose view a page is, so it is one click away from every page. "Relays by
# country and network" (/map) is the second tab of Relays, not a place: the page is a ranked chart and two tables.
PLACES = [("Relays", "/relays"), ("Events", "/events"), ("Statistics", "/stats"), ("Coverage", "/coverage"),
          ("About", "/about")]
OPERATOR_PLACES = [("Status", "/status"), ("Config", "/config")]
# /rank arrives at v0.10: from then on a place of every reader, after About
RANK_PLACE, RANK_FROM = ("Rank", "/rank"), (0, 10)
# a monitor-only installation (web.md#states): the places of collected data are shown, not linked, on every page
MONITOR = "not collected: this installation runs only the census"
MONITOR_OFF = {"Events": MONITOR}      # coverage and statistics pages exist and say "not collected" (web.md:406)
MONITOR_WAYS = ['[collect] default = "full"', "bigbrotr config check", "bigbrotr config env", "docker compose up -d"]


@dataclass
class Page:
    """One product page. `file` is its name in product/; `route` the address it is served at."""
    file: str
    route: str
    title: str
    body: str
    place: str = None               # the current place of the bar
    json: str = None                # the JSON twin of the page
    cli: str = None                 # the same in a terminal
    operator: bool = True           # a token holder (the default mode is private: every page needs a token)
    public: bool = False            # served in public mode
    verdict: str = "ok"             # the verdict of /v1/status that the context line shows a token holder
    verdict_reason: str = None
    as_of: str = None               # "data as of", when it is not the shared moment
    as_of_words: str = None         # replaces "data as of" when the store does not answer
    home: bool = False              # the home has the universal box in the page, not in the bar
    own_box: bool = False           # a page with the universal box of its own (the answers of /go): no box in the bar
    disabled: dict = dc_field(default_factory=dict)   # a place whose data does not exist yet: its reason
    script: bool = False            # the status page: the one embedded script
    state: str = None               # the state this file shows (web.html lists it)
    status: int = 200               # the HTTP status of the page
    footer_extra: str = None
    snapshot: str = None            # the demo snapshot (web.md#demo): its date; static files, no operator, no search
    store_down: bool = False        # ClickHouse does not answer: the documents of the page answer 503, so no link to them
    version: str = None             # a page of a later stage shows the version that brings it (analytics 0.8.0, search 0.9.0, rank 0.10.0)
    identity: str = S.IDENTITY_NAME   # [identity] name: the context line of an anonymous reader names the installation ("" when not set)
    permalinks: list = dc_field(default_factory=list)     # the address of the page at this instant
    description: str = None         # the share text of a public page (web.md#share): the numbers and the date, no content of strangers
    share_title: str = None         # the whole title of a public page, when it is not "<title> · <installation>"


def bar(p):
    """The navigation hides what the visitor cannot open (web.md#access): an anonymous visitor in private mode can
    open only /login, so the bar holds the brand alone."""
    anon_private = not p.operator and not p.public and not p.snapshot
    places = [] if anon_private else list(PLACES) + (OPERATOR_PLACES if p.operator else [])
    if places and p.version and tuple(int(x) for x in p.version.split(".")[:2]) >= RANK_FROM:
        places.insert(places.index(("About", "/about")) + 1, RANK_PLACE)
    links = []
    for label, path in places:
        cur = ' aria-current="page"' if p.place == label else ""
        if label in p.disabled:
            links.append(f'<a class="off" aria-disabled="true"{cur} title="{esc(p.disabled[label])}">{label}</a>')
        else:
            links.append(f'<a href="{esc(href(path))}"{cur}>{label}</a>')
    find = ""
    if not p.home and not p.own_box and not p.snapshot and not anon_private:
        find = ('<form class="find" action="/go" role="search" aria-label="Open from the bar"><label class="sr" for="q">An event id, an npub, a relay, a kind or a hashtag to open</label>'
                f'<input class="field" id="q" name="q" type="search" placeholder="{BOX_WORDS}" spellcheck="false" autocomplete="off">'
                '<button>Go</button></form>')
    return ('<header class="bar"><div class="in">\n'
            f'  <a class="brand" href="{href("/")}"><svg></svg>BigBrotr</a>\n'
            + (f'  <nav aria-label="Places">{"".join(links)}</nav>\n' if links else "")
            + f"  {find}\n</div></header>")


def context(p):
    """The context line under the bar. It says whose page this is, once, above the first number.

    An anonymous reader in public mode: the name of the installation ([identity] name of /v1/meta), "a BigBrotr
    installation", "data as of", and the link About. With no name set: "A BigBrotr installation". The version is
    in the footer; the configuration hash is not shown (it is in the cite line and in /v1/meta).
    A token holder: the version, the configuration hash, "data as of", the verdict, "log out"; a role that runs
    another hash is named. An anonymous reader in private mode can open only /login: the line says "private mode"
    and nothing of the installation."""
    when = p.as_of_words or f"data as of {p.as_of or asof()}"
    if p.operator:
        cfg = S.CONFIG_OF.get(p.file) or (S.CONFIG_PUBLIC if p.public else S.CONFIG)    # access is a key of the file: a public installation has its own hash
        # a role that runs another hash than serve is named (web.md#context)
        behind = S.CONFIG_BEHIND.get(p.file)
        lag = f"{SEP}{behind[0]} runs {d(behind[1])}" if behind else ""
        left = f'<span class="v">BigBrotr {d(p.version or S.VERSION)}{SEP}config {d(cfg)}{lag}{SEP}{when}</span>'
        word = {"ok": "ok", "warn": "warn", "fail": "fail"}[p.verdict]
        reason = f" {d(p.verdict_reason)}" if p.verdict_reason else ""
        right = (f'<span class="who"><a class="verdict" href="{href("/status")}">status {lens("verdict", p.verdict, word)}{reason}</a>'
                 f'· operator <form class="out" action="/logout" method="post"><button>log out</button></form></span>')
    elif p.public or p.snapshot:
        name = f"<b>{esc(p.identity)}</b>{SEP}a BigBrotr installation" if p.identity else "A BigBrotr installation"
        left = f'<span class="v">{name}{SEP}{when}{SEP}{a("/about", "About")}</span>'
        right = f'<span class="who"><b>Snapshot of {day(p.snapshot)}, not live</b></span>' if p.snapshot else ""
    else:                               # a page served without a token in private mode
        left, right = '<span class="v">A BigBrotr installation</span>', '<span class="who">private mode</span>'
    return f'<section class="ctx" aria-label="This installation and its data"><div class="wrap">{left}{right}</div></section>'


def wbr(url):
    """An address that may break only after ? and &: a value in it stays whole."""
    path, q_, rest = esc(url).partition("?")
    # a path breaks after a slash, never at a hyphen inside a name (/v1/stats/authors-per-kind)
    path = "/".join(f'<span class="nowrap">{s}</span>' if "-" in s else s for s in path.split("/"))
    e = (path + q_ + rest).replace("?", "?<wbr>").replace("&amp;", "&amp;<wbr>")
    # a key=value pair never breaks inside its value (a month 2026-11 stays whole)
    return re.sub(r"(?<=<wbr>)([^<&]{1,12}=[^<&]{1,16})(?=&|$)", r'<span class="nowrap">\1</span>', e)


def footer(p):
    """The footer: the version, "read-only", the access mode, the API reference, and for an anonymous reader "operator
    login" (a bug report needs the version, so a visitor has it here). About is a place of the bar and a link of the
    context line."""
    # in private mode an anonymous visitor can open only /login: /about and /docs answer 401 (api.md#access)
    anon_private = not p.operator and not p.public and not p.snapshot
    if p.snapshot:
        first = [f"<b>BigBrotr {d(p.version or S.VERSION)}</b>", f"snapshot of {day(p.snapshot)}, not live",
                 "static files made by <code>bigbrotr serve snapshot</code>", f'<a href="{doc("api")}">API reference</a>']
    else:
        # the listen address is an operator fact: an anonymous page does not show it
        first = [f"<b>BigBrotr {d(p.version or S.VERSION)}</b>", "read-only"]
        if p.operator:
            first.append(f"served by <code>serve</code> on {d(S.LISTEN)}")
        first.append(f"{'public' if p.public else 'private'} mode")
        if not anon_private:
            first.append(a("/docs", "API reference"))
        if not p.operator:
            first.append(a("/login", "operator login"))
    if p.footer_extra:
        first.append(p.footer_extra)
    lines = ["<p>" + SEP.join(first) + "</p>"]
    lines.append('<p class="specimen">Specimen: every number on this page is a mockup.</p>')
    return '<footer class="foot-web"><div class="wrap">\n  ' + "\n  ".join(lines) + "\n</div></footer>"


def twins(p):
    """The JSON twins of the page, its command and its permalink, one line each."""
    out = []
    documents = p.json if isinstance(p.json, list) else [p.json] if p.json else []
    for j in documents:
        twin = f"<code>{wbr(j)}</code>" + (" (it answers 503 now)" if p.store_down else "")
        if p.snapshot:                  # static files: the twin is not among them
            out.append(f"as JSON: {twin}")
        else:
            out.append("as JSON: " + (twin if p.store_down else f'<a href="{esc(j)}">{twin}</a>'))
    if p.cli:
        out.append(f"in a terminal: <code>{unbroken(esc(p.cli))}</code>")
    out += p.permalinks
    # an address and a command are mono values, not running text
    return "".join(f'<p class="twin" data-check-skip="measure">{x}</p>' for x in out)


SOURCE = re.compile(r'\s*<div class="src">(.*?)</div>', re.S)
METHOD = re.compile(r'\s*<details class="fold how"(?: open)?><summary>(.*?)</summary><div class="fold-b">(.*?)</div></details>', re.S)
# the places of what the charts of a page add to its folds (tools/charts.py)
NUMBERS, SOURCES = "<!-- numbers --><!-- /numbers -->", "<!-- sources --><!-- /sources -->"


def folded(body, p):
    """The body of a page, and what a reader may want and nobody needs to read the page, closed, once, at its end: the
    numbers of its charts, how they are counted, and what to cite, to download and to query."""
    methods = [text for _, text in METHOD.findall(body)]
    body = METHOD.sub("", body)
    sources = list(dict.fromkeys(SOURCE.findall(body)))
    body = SOURCE.sub("", body)
    folds = NUMBERS
    if methods:
        folds += '<details id="method"><summary><h2>How it is counted</h2></summary><div class="prose">' + "".join(methods) + "</div></details>"
    cited = "".join(f'<div class="src">{s}</div>' for s in sources) + SOURCES + twins(p)
    if cited != SOURCES or "<!-- chart:" in body:
        folds += f'<details id="cite"><summary><h2>Cite, download, query</h2></summary>{cited}</details>'
    return f'{body}\n<div class="folds">{folds}</div>'


# specimen only: lets a frame of web.html force a theme (system/theme.js); the product has no such script. It is a
# file, never text in the page: the content security policy of the product allows script-src 'self' only.
THEME_SCRIPT = '<script src="../system/theme.js"></script>'


def snapshot_body(p):
    """A snapshot is static files: a JSON twin is not among them, so the source line names its resource as text,
    and every "as of" is the moment of the snapshot."""
    if not p.snapshot:
        return p.body
    body = re.sub(r'<a href="(/v1/[^"]*)">JSON</a>',
                  lambda m: '<span class="json-text">JSON ' + wbr(html.unescape(m.group(1))) + "</span>", p.body)
    return body.replace(f"as of {asof()}", f"as of {p.as_of}")


def nip_whole(body):
    """A NIP name never breaks at its hyphen: "NIP-09" is one word. Text only, never inside a tag or a pre.
    A short inline command with a space keeps its words on one line."""
    parts = re.split(r"(<pre[\s\S]*?</pre>|<[^>]+>)", body)
    body = "".join(s if s.startswith("<") else re.sub(r"\bNIP-(\d{2,3})\b", r'<span class="nowrap">NIP-\1</span>', s)
                   for s in parts)
    # a short command or setting in a sentence stays on one line ("bigbrotr config check", since = "all")
    return re.sub(r"<code>([^<]{1,32})</code>",
                  lambda m: f'<code class="nowrap">{m.group(1)}</code>' if " " in m.group(1) else m.group(0), body)


def share(p, title):
    """What a public page gives to a program that draws a link: the title, one sentence with the numbers and the
    date, one card. No content of strangers (no text of an event, no profile name, no NIP-05 name): ids, kinds,
    counts and dates only. A page served with a token, and every page in private mode, has none of it."""
    if not p.public or p.operator or p.snapshot or p.status != 200:
        return ""
    desc = p.description or f"{p.title}, as {p.identity or 'a BigBrotr installation'} sees it. Data as of {S.AS_OF:%Y-%m-%d}."
    url = S.ORIGIN + p.route
    # one URL per thing: the canonical link has no parameter that only changes the view
    canonical = S.ORIGIN + re.sub(r"[?&](?:view|limit|cursor|sort|tables|refresh)=[^&]*", "", p.route)
    tags = [f'<link rel="canonical" href="{esc(canonical)}">',
            f'<meta name="description" content="{esc(desc)}">',
            f'<meta property="og:title" content="{esc(title)}">', f'<meta property="og:description" content="{esc(desc)}">',
            '<meta property="og:type" content="website">', f'<meta property="og:url" content="{esc(url)}">',
            f'<meta property="og:site_name" content="{esc(p.identity or "BigBrotr")}">',
            f'<meta property="og:image" content="{S.ORIGIN}/static/social-card.png">']
    return "\n".join(tags) + "\n"


# What a crawler may keep (web.md#crawlers). In private mode nothing. In public mode the aggregate pages can be indexed;
# the pages of events, event lists, authors, the search and the resolver carry noindex: a crawler would walk hundreds
# of millions of pages against the anonymous budget, and a search engine keeps a page after its event was deleted.
NOINDEX_ROUTES = ("/events", "/authors", "/search", "/go", "/rank", "/status", "/config", "/login")


def robots(p):
    if not p.public or p.operator:
        return '<meta name="robots" content="noindex, nofollow">\n'
    if p.route.startswith(NOINDEX_ROUTES) or p.status != 200:
        return '<meta name="robots" content="noindex">\n'
    return ""


def render(p):
    head_script = THEME_SCRIPT
    status_js = '\n<script src="../system/status.js" defer></script>' if p.script else ""
    # the thing first, then the installation: a tab and a shared link name both
    named = p.public and not p.operator and p.identity
    title = p.share_title or f"{p.title} · {p.identity if named else 'BigBrotr'}"
    return ("<!doctype html>\n<html lang=\"en\">\n<head>\n" + head_script + "\n"
            '<meta charset="utf-8">\n<meta name="viewport" content="width=device-width, initial-scale=1">\n'
            f"<title>{esc(title)}</title>\n" + robots(p) + share(p, title) + '<link rel="stylesheet" href="../system/bigbrotr.css">'
            + status_js + "\n</head>\n<body>\n"
            '<a class="skip" href="#main">Skip to content</a>\n'
            + bar(p) + "\n" + context(p) + "\n"
            + f'<main id="main" class="wrap">\n{nip_whole(folded(snapshot_body(p), p))}\n</main>\n' + footer(p) + "\n</body>\n</html>\n"
            ).replace(VERSION_MARK, p.version or S.VERSION).replace(DOCS_MARK, ".".join((p.version or S.VERSION).split(".")[:2]))


def keyboard_scroll(html):
    """A box that can scroll sideways (pre.code, pre.term, .scroll-x) takes the focus (tabindex 0), so that the
    arrow keys scroll it; its focus ring is the ring of every control."""
    return re.sub(r'<(pre|div) class="((?:code|term|scroll-x)\b[^"]*)"(?![^>]*tabindex)', r'<\1 class="\2" tabindex="0"', html)


# ---------------------------------------------------------------- helpers of one group of pages
# Each group adds its helpers between its two lines; a helper that two groups need moves up, to the parts above.
# group event: the event page and the event list
# end of group event
# group author: the author page
# end of group author
# group stats: the statistics index, the question pages, the headline numbers
# end of group stats
# group operator: status, configuration, about, login
# end of group operator
# group new: compare, kinds, the map tab, the error pages
# end of group new
