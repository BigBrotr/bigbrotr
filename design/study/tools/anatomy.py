"""The anatomy of a page on web.html: a screenshot of the top of the event page with numbered pins, and the list
that names each part. The pins are measured on the page, so they follow the template.

Run from the design/ folder after a build (it needs a browser):

    uv run --with playwright --with pillow python3 study/tools/anatomy.py
"""
import asyncio
import io
import re
from pathlib import Path

from PIL import Image
from playwright.async_api import async_playwright

STUDY = Path(__file__).resolve().parents[1]
SHOT = "screens/study-product-event-1400-light.webp"
W, MAX = 1400, 2000
# (selector, the words of the part): each part as the reader sees it, top to bottom
PARTS = [
    ("header.bar", '<b>The bar</b>: "BigBrotr", the places "Relays", "Events", "Statistics", "Coverage", "About" (from v0.10 also '
                   '"Rank"; for a token holder also "Status" and "Config"), and one box: "Event id, npub, relay, kind or #hashtag". '
                   'Night in both themes; the current place is underlined.'),
    (".ctx", '<b>The context line</b>: whose page this is and of when: the name of the installation, "a BigBrotr installation", '
             '"data as of" and a link to "About". A token holder sees the version, the configuration hash, "data as of", the '
             'verdict "status ●ok" and "log out".'),
    ("main .title", '<b>The title line</b>: "Event" and the id in mono, the link "JSON" at the right. Under it the facts: the '
                    'kind with its name, "id recomputed", "signature verified", the level, the <code>note1</code> form.'),
    ("main .answer", '<b>The answer in short</b>, in three parts: on how many of the author\'s write relays it is, and where it '
                     'is absent; the collected relays by what each said of it (served, announced, absent at the last check, not '
                     'asked, refused, cannot be proved), with one bar; the first live sighting after <code>created_at</code>, the '
                     'relays that did not return it when asked again, and what cites it.'),
    ("main .answer .src", '<b>The source line</b>: the views (<code>bb.presence_of</code>, <code>bb.write_relay_span</code>), '
                            '"as of", "JSON", "SQL". It closes every block.'),
    ("#content", '<b>"Content"</b>: the author, with the names "as written, not checked"; the content as plain text, its links '
                 'not followed; the time, the size and the tags. An event with a mark is shown the same way, with its mark.'),
    ("#facts", '<b>"Event"</b>: the stored fields, with "id check", "signature", "marks", the insert day and its provenance.'),
    ("#provenance", '<b>"Which relays had it"</b>: the heading of a group and one sentence on what absence means.'),
    ("#timeline", '<b>"Provenance timeline"</b>: one mark per relay at its first live sighting, as time after '
                  '<code>created_at</code> on a log axis (1 min, 1 h, 1 d); under 2 s it reads "&lt; 2 s".'),
]


async def main():
    async with async_playwright() as p:
        b = await p.chromium.launch()
        pg = await b.new_page(viewport={"width": W, "height": 900}, device_scale_factor=1, color_scheme="light")
        await pg.goto((STUDY / "product" / "event.html").as_uri() + "?theme=light")
        await pg.evaluate("document.fonts.ready")
        boxes = [await pg.evaluate("s => { const e = document.querySelector(s); if (!e) return s;"
                                   " const r = e.getBoundingClientRect(); return [r.left, r.top + scrollY]; }", s) for s, _ in PARTS]
        missing = [b_ for b_ in boxes if isinstance(b_, str)]
        if missing:
            raise SystemExit(f"anatomy: event.html has no {missing}")
        png = await pg.screenshot(clip={"x": 0, "y": 0, "width": W, "height": MAX}, full_page=True)
        await b.close()
    Image.open(io.BytesIO(png)).convert("RGB").save(STUDY / SHOT, "WEBP", quality=82, method=6)
    pins = "".join(f'<span class="pin" style="left:{x / W * 100:.2f}%;top:{(y + 12) / MAX * 100:.2f}%">{i}</span>'
                   for i, (x, y) in enumerate(boxes, 1) if y < MAX - 20)
    items = "".join(f'<li><span class="n">{i}</span><div>{words}</div></li>' for i, (_, words) in enumerate(PARTS, 1))
    block = (f'<!-- anatomy -->\n    <figure class="shot"><div class="pins"><img src="{SHOT}" width="{W}" height="{MAX}" '
             f'alt="The top of the event page at 1400 px, light theme, with the numbers 1 to {len(PARTS)} on its parts.">'
             f'{pins}</div><figcaption>The top <span class="d">{MAX:,}</span> px of the event page at <span class="d">1400</span> px, light theme, drawn smaller to the '
             'width of this column. <a href="product/event.html?theme=light">Open the page alone</a> to see it at full '
             f'size.</figcaption></figure>\n    <ol class="anat">{items}</ol>\n    <!-- /anatomy -->')
    web = STUDY / "web.html"
    text = web.read_text()
    text, k = re.subn(r"<!-- anatomy -->.*?<!-- /anatomy -->", lambda m: block, text, flags=re.S)
    if k != 1:
        raise SystemExit("web.html: no <!-- anatomy --> block")
    web.write_text(text)
    print(f"anatomy: wrote {SHOT} and {len(PARTS)} parts")


asyncio.run(main())
