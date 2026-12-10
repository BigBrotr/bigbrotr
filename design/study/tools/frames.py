"""Write the measured parts of web.html and docs.html: the height of every frame, and the table of sizes.

A frame shows a whole product page, with no inner scroll and no blank band under the footer. Its iframe is
exactly as tall as the page at the width of the frame (1400 or 390 px). This tool measures each page with
Chromium and writes `--h` on each frame. A narrow frame also gets `--hn`, the height of the page at 320 px:
under 390 px the narrow frame is the window, and the page is taller there. It also counts the bytes of the product pages and of the product
stylesheet, and writes the table between <!-- sizes --> and <!-- /sizes --> in web.html.

    uv run --with playwright python3 study/tools/frames.py            write the heights and the sizes
    uv run --with playwright python3 study/tools/frames.py --check    fail if a height or a size is stale

Run it after a product page or a product stylesheet changes. The height is document.documentElement.scrollHeight
with the viewport as tall as the page, with no slack: a height that is too small shows as a cut footer, so a
stale height is seen at once. The build check does not run this tool, because it needs a browser.
"""
import asyncio
import gzip
import re
import sys
from pathlib import Path

STUDY = Path(__file__).resolve().parent.parent
SYSTEM = STUDY / "system"
PAGES = ["web.html", "docs.html"]
FRAME = re.compile(r'<div class="frame (wide|narrow)" style="--h:(\d+)px(?:;--hn:(\d+)px)?">(.*?<iframe src="([^"]+)")', re.S)
WIDTH = {"wide": 1400, "narrow": 390}
NARROWEST = 320   # the narrowest window the specimen supports
SIZES = re.compile(r"(<!-- sizes -->)(.*?)(<!-- /sizes -->)", re.S)
# the product pages in the table of sizes: file, the path it is served at, words about it
SIZE_PAGES = [
    ("event.html", "/events/5c8e04b7…", ""),
    ("relay.html", "/relays/wss/relay.damus.io", ""),
    ("status.html", "/status", ""),
    ("status-down.html", "/status", "ClickHouse down"),
    ("relays.html", "/relays", ""),
    ("index.html", "/", ""),
    ("event-unrecorded.html", "/events/9e4a07c1…", ""),
    ("empty.html", "/", "on the first start"),
    ("error.html", "/events/5c8e04b7…", "503"),
    ("not-found.html", "/events/1b11c0a9…", "404"),
    ("docs-article.html", "/docs/configure/levels", ""),
    ("api-docs.html", "/docs", ""),
    ("api-problems.html", "/docs/problems", ""),
]
PARTS = ["tokens.css", "base.css", "signs.css", "charts.css", "web.css", "docs.css"]


def gz(data):
    return len(gzip.compress(data, 9, mtime=0))


def sizes_html():
    """The table of sizes, from the files as they are."""
    rows = []
    for name, path, words in SIZE_PAGES:
        data = (STUDY / "product" / name).read_bytes()
        where = f'<span class="d">{path}</span>' + (f"&nbsp;· {words}" if words else "")
        rows.append(f'<tr><td><code>{name}</code></td><td>{where}</td>'
                    f'<td class="num">{len(data):,}</td><td class="num">{gz(data):,}</td></tr>')
    css = []
    for name in PARTS:
        data = (SYSTEM / name).read_bytes()
        css.append(f'<tr><td><code>system/{name}</code></td><td class="num">{len(data):,}</td><td class="num">{gz(data):,}</td></tr>')
    one = (SYSTEM / "bigbrotr.css").read_bytes()
    css.append(f'<tr><td><b>the one stylesheet</b> <code>system/bigbrotr.css</code></td>'
               f'<td class="num"><b>{len(one):,}</b></td><td class="num"><b>{gz(one):,}</b></td></tr>')
    fonts = sorted((SYSTEM / "fonts").glob("*.woff2"))
    font_bytes = sum(f.stat().st_size for f in fonts)
    return (f'<p class="lede">Measured on the specimen files by <code>tools/frames.py</code>. The charts are inline SVG inside '
            f'the HTML; the fonts are <span class="d">{len(fonts)}</span> self-hosted files, <span class="d">{font_bytes:,}</span> bytes, and are not counted. '
            'gzip is at level 9. Every product page links the one stylesheet.</p>\n'
            '  <div class="cols-2" style="align-items:start">\n'
            '    <div class="scroll-x"><table class="spec sizes compare"><thead><tr><th>Page</th><th>Served at</th>'
            '<th class="num">Bytes</th><th class="num">gzip</th></tr></thead><tbody>' + "".join(rows) + '</tbody></table></div>\n'
            '    <div class="scroll-x"><table class="spec sizes compare"><thead><tr><th>Stylesheet</th>'
            '<th class="num">Bytes</th><th class="num">gzip</th></tr></thead><tbody>' + "".join(css) + '</tbody></table></div>\n'
            '  </div>\n  ')


async def measure(browser, src, width):
    page = await browser.new_page(viewport={"width": width, "height": 900})
    file, _, query = src.partition("?")
    await page.goto((STUDY / file).as_uri() + ("?" + query if query else ""))
    await page.evaluate("document.fonts.ready")
    await page.wait_for_timeout(300)
    height = 0
    for _ in range(5):
        now = await page.evaluate("document.documentElement.scrollHeight")
        if now == height:
            break
        height = now
        await page.set_viewport_size({"width": width, "height": height})
        await page.wait_for_timeout(150)
    await page.close()
    return height


async def main(check):
    from playwright.async_api import async_playwright
    stale = []
    async with async_playwright() as p:
        browser = await p.chromium.launch()
        cache = {}
        for name in PAGES:
            path = STUDY / name
            text = path.read_text()
            out, last = [], 0
            for m in FRAME.finditer(text):
                kind, src = m.group(1), m.group(5)
                keys = [(src, WIDTH[kind])] + ([(src, NARROWEST)] if kind == "narrow" else [])
                for key in keys:
                    if key not in cache:
                        cache[key] = await measure(browser, *key)
                style = f"--h:{cache[keys[0]]}px" + (f";--hn:{cache[keys[1]]}px" if kind == "narrow" else "")
                out.append(text[last:m.start()])
                out.append(f'<div class="frame {kind}" style="{style}">{m.group(4)}')
                last = m.end()
                said = f"--h:{m.group(2)}px" + (f";--hn:{m.group(3)}px" if m.group(3) else "")
                if style != said:
                    stale.append(f"{name}: {src}: the frame says {said}, the page measures {style}")
            out.append(text[last:])
            new = "".join(out)
            if name == "web.html":
                body = sizes_html()
                m = SIZES.search(new)
                if not m:
                    stale.append("web.html: no <!-- sizes --> marker")
                elif m.group(2) != body:
                    stale.append("web.html: the table of sizes is stale")
                    new = new[:m.start(2)] + body + new[m.end(2):]
            if not check and new != text:
                path.write_text(new)
                print("frames: wrote", name)
        await browser.close()
    if check and stale:
        print("\n".join("frames: " + s for s in stale))
        print("frames: run study/tools/frames.py")
        return 1
    print(f"frames: {len(cache)} page views measured" + ("" if check else f", {len(stale)} parts changed"))
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main("--check" in sys.argv[1:])))
