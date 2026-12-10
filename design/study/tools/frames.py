"""Set the height of every frame of web.html and docs.html to the height of the page it shows.

A frame shows a whole product page, with no inner scroll. Its iframe is as tall as the page at the width of
the frame (1400 or 390 px). This tool measures each page with Chromium and writes `--h` on each frame.

    uv run --with playwright python3 study/tools/frames.py            write the heights
    uv run --with playwright python3 study/tools/frames.py --check    fail if a height is stale

Run it after a product page changes. The height is document.documentElement.scrollHeight with the viewport
as tall as the page, plus 2 % of slack. The build check does not run this tool, because it needs a browser.
"""
import asyncio
import math
import re
import sys
from pathlib import Path

from playwright.async_api import async_playwright

STUDY = Path(__file__).resolve().parent.parent
PAGES = ["web.html", "docs.html"]
FRAME = re.compile(r'<div class="frame (wide|narrow)" style="--h:(\d+)px">(.*?<iframe src="([^"]+)")', re.S)
WIDTH = {"wide": 1400, "narrow": 390}


async def measure(browser, src, width):
    page = await browser.new_page(viewport={"width": width, "height": 900})
    file, _, query = src.partition("?")
    await page.goto((STUDY / file).as_uri() + ("?" + query if query else ""))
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
    return math.ceil(height * 1.02)


async def main(check):
    stale = []
    async with async_playwright() as p:
        browser = await p.chromium.launch()
        cache = {}
        for name in PAGES:
            path = STUDY / name
            text = path.read_text()
            out, last = [], 0
            for m in FRAME.finditer(text):
                key = (m.group(4), WIDTH[m.group(1)])
                if key not in cache:
                    cache[key] = await measure(browser, *key)
                out.append(text[last:m.start()])
                out.append(f'<div class="frame {m.group(1)}" style="--h:{cache[key]}px">{m.group(3)}')
                last = m.end()
                # a few pixels of difference between two runs are not a stale height
                if abs(cache[key] - int(m.group(2))) > 8:
                    stale.append(f"{name}: {m.group(4)} at {key[1]} px is {cache[key]} px, the frame says {m.group(2)} px")
            out.append(text[last:])
            new = "".join(out)
            if not check and stale and new != text:
                path.write_text(new)
                print("frames: wrote", name)
        await browser.close()
    if check and stale:
        print("\n".join("frames: " + s for s in stale))
        print("frames: run study/tools/frames.py")
        return 1
    print(f"frames: {len(cache)} page views measured" + ("" if check else f", {len(stale)} heights changed"))
    return 0


if __name__ == "__main__":
    sys.exit(asyncio.run(main("--check" in sys.argv[1:])))
