"""The generated parts of web.html: the frames of the key pages and the catalogue of every route.

build.py calls fill(text, pages) with the pages of tools/routes. The catalogue lists each route with the files
that draw it and the state that each file shows (web.Page.state). The frames show a few key pages whole; their
heights (--h, --hn) are measured by tools/frames.py, and fill() keeps the heights that the page already holds.
"""
import html
import re

# the key pages: file, a heading, words under the heading, the frames (kind, theme)
FRAMES = [
    ("home-public.html", "The home", "What a visitor sees first: whose page this is, the headline numbers of the last complete month "
     "with their change, what changed, and where to go.",
     [("wide", "light"), ("wide", "dark"), ("narrow", "light")]),
    ("event.html", "The event page", "The page that only this product has: the event, then where, when and how BigBrotr "
     "saw it, where it is absent with its proof, and where it cannot say. In both themes.",
     [("wide", "light"), ("wide", "dark"), ("narrow", "light")]),
    ("relays.html", "The relay list", "The directory: what each relay offers, for a person who chooses one. A box to tick per relay "
     "leads to the comparison.",
     [("wide", "light"), ("narrow", "light")]),
    ("relay.html", "The relay page", "One relay, for the person who chooses it and for the person who runs it: one line of answer, "
     "four figures, the fact sheet, and what this installation asks of the relay.",
     [("wide", "light"), ("wide", "dark"), ("narrow", "light")]),
    ("status.html", "The operator view", "The verdict, then the first screen of `bigbrotr status` in its order and its words, "
     "then the parts. In both themes.",
     [("wide", "light"), ("wide", "dark"), ("narrow", "light")]),
    ("stats-replication.html", "A statistics question", "One question on the template: the question as the title, the answer with "
     "its change, the chart with its numbers, how it is counted, and how to use the numbers.",
     [("wide", "light"), ("narrow", "dark")]),
]
SCALES = ('<span class="at"><span class="s88">, shown at 88 %</span><span class="s78">, shown at 78 %</span>'
          '<span class="s67">, shown at 67 %</span><span class="s57">, shown at 57 %</span>'
          '<span class="s42">, shown at 42 %</span><span class="s0">, not drawn on a narrow screen</span></span>')
HEIGHT = re.compile(r'<div class="frame (wide|narrow)" style="(--h:\d+px(?:;--hn:\d+px)?)">.*?<iframe src="([^"]+)"', re.S)
DEFAULT = {"wide": "--h:2000px", "narrow": "--h:3000px;--hn:3400px"}


def esc(s):
    return html.escape(s, quote=False)


def shown_route(route):
    """A route as the label shows it: a long id, npub or naddr is cut after its first 12 characters."""
    route = re.sub(r"([0-9a-z]{12})[0-9a-z]{13,}", r"\1…", route)
    return route if len(route) <= 44 else route[:43] + "…"      # every page route of the relay fits; a long query is cut


def frames_html(pages, heights):
    by_file = {p.file: p for p in pages}
    links, parts = [], []
    for file, head, words, frames in FRAMES:
        if file not in by_file:
            continue
        p = by_file[file]
        pid = "p-" + file.removesuffix(".html")
        links.append(f'<li><a href="#{pid}">{esc(head)}</a></li>')
        parts.append(f'<h3 id="{pid}">{esc(head)}</h3><p>{esc(words)}</p>')
        route = esc(shown_route(p.route))
        for kind, theme in frames:
            src = f"product/{file}?theme={theme}"
            style = heights.get((kind, src), DEFAULT[kind])
            px = "1400" if kind == "wide" else "390"
            label = (f'<span class="d">{route}</span>&nbsp;· {px} px&nbsp;· {theme}{SCALES}' if kind == "wide" else
                     f'<span class="d">{route}</span><span class="px">&nbsp;· {px} px</span>&nbsp;· {theme}')
            parts.append(f'<div class="frames bleed"><div class="frame {kind}" style="{style}"><p class="label"><span>{label}</span>'
                         f'<a href="{src}">open alone</a></p><div class="view"><iframe src="{src}" '
                         f'title="{esc(head)}, {px} px, {theme}"></iframe></div></div></div>')
    return ('<ul class="linkrow" aria-label="Pages">' + "".join(links) + "</ul>\n"
            '  <p class="cap">Every frame shows the whole page, with no inner scroll. The 1400 px frames leave the text column and '
            "take the width of the window: at full size from a 1420 px window, a step smaller below, with the scale in the label; "
            "under 640 px only the 390 px frames show. Each frame opens alone. Every other page is in the route catalogue.</p>\n  "
            + "\n  ".join(parts))


def catalogue_html(pages):
    routes, order = {}, []
    for p in pages:
        if p.route not in routes:
            routes[p.route] = []
            order.append(p.route)
        routes[p.route].append(p)
    items = []
    for route in order:
        files = []
        for p in routes[route]:
            status = "" if p.status == 200 else f'<span class="d">{p.status}</span>, '
            files.append(f'<a href="product/{p.file}"><code>{esc(p.file)}</code></a> ({status}{esc(p.state or "as most people see it")})')
        items.append(f'<li><span><span class="d">{esc(shown_route(route))}</span>: ' + "; ".join(files) + "</span></li>")
    return (f'<p class="lede">Every route of the web interface (<code>docs/spec/web.md</code>) and every file that draws it, made '
            f'from the templates of <code>tools/web.py</code> by the modules of <code>tools/routes/</code>, with the state each file '
            f'shows. <span class="d">{len(order)}</span> routes, <span class="d">{len(pages)}</span> files. This list is generated.</p>\n'
            '  <ul class="rules routes">' + "".join(items) + "</ul>")


def fill(text, pages):
    heights = {(m.group(1), m.group(3)): m.group(2) for m in HEIGHT.finditer(text)}
    for name, body in (("frames:pages", frames_html(pages, heights)), ("routes", catalogue_html(pages))):
        pattern = re.compile(rf"(<!-- {re.escape(name)} -->).*?(<!-- /{re.escape(name)} -->)", re.S)
        if not pattern.search(text):
            raise SystemExit(f"web.html: no <!-- {name} --> block")
        text = pattern.sub(lambda m: m.group(1) + "\n  " + body + "\n  " + m.group(2), text)
    return text
