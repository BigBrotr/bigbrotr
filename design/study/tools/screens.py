"""Render the screenshots of the specimen into study/screens/.

Run from the design/ folder:

    uv run --with playwright --with pillow python3 study/tools/screens.py

Writes WebP files:
    study-<page>-<section>.webp                chosen sections of the specimen pages, light theme (the top 2000 px)
    study-index-cover-{light,dark}.webp        the cover of the overview
    study-thumb-<page>.webp                    the pictures of the page cards on the overview
    study-product-<page>-<width>-<theme>.webp  the event, relay and status pages at 1400 and 390 px, light and dark
"""
import asyncio
import io
from pathlib import Path

from PIL import Image
from playwright.async_api import async_playwright

STUDY = Path(__file__).resolve().parents[1]
OUT = STUDY / "screens"
SECTIONS = {"index": ["one"], "foundations": ["identity", "colour", "type", "lens"], "terminal": ["three", "messages"],
            "data": ["forms", "palette"], "docs": ["reference"], "names": ["vocabulary", "changes"]}
PRODUCT = ["event", "relay", "status"]
MAX = 2000   # CSS px: a screenshot shows the top of a long section or page
# the pictures of the page cards on the overview: the file, and the CSS selector of the part to show
THUMBS = {"foundations": ("foundations.html", "#identity .id-cons"), "terminal": ("terminal.html", "#three"),
          "web": ("product/event.html", "main"), "data": ("data.html", "#forms .chart"),
          "docs": ("product/api-docs.html", "main"), "names": ("names.html", "#vocabulary")}
FLAT = ".flag{display:none!important} .sec,.doc section{margin-top:0!important;border-top:none!important;padding:32px 0 24px!important}"


def save(png, path, width=None):
    im = Image.open(io.BytesIO(png)).convert("RGB")
    if width and im.width > width:
        im = im.resize((width, round(im.height * width / im.width)), Image.LANCZOS)
    im.save(path, "WEBP", quality=86, method=6)


async def render(browser):
    for theme in ("light", "dark"):
        page = await browser.new_page(viewport={"width": 1400, "height": 900}, color_scheme=theme, device_scale_factor=2)
        await page.goto((STUDY / "index.html").as_uri())
        await page.add_style_tag(content=FLAT)
        await page.wait_for_timeout(400)
        save(await page.locator(".hero").screenshot(), OUT / f"study-index-cover-{theme}.webp", 1600)
        if theme == "light":
            for name, sections in SECTIONS.items():
                await page.goto((STUDY / f"{name}.html").as_uri())
                await page.add_style_tag(content=FLAT)
                await page.wait_for_timeout(500)
                for sid in sections:
                    box = await page.locator(f"main section#{sid}").bounding_box()
                    clip = {"x": 0, "y": box["y"], "width": 1400, "height": min(box["height"], MAX)}
                    save(await page.screenshot(full_page=True, clip=clip), OUT / f"study-{name}-{sid}.webp", 1600)
        await page.close()
        if theme == "light":
            page = await browser.new_page(viewport={"width": 880, "height": 550}, color_scheme=theme, device_scale_factor=1)
            for name, (file, selector) in THUMBS.items():
                await page.goto((STUDY / file).as_uri())
                await page.add_style_tag(content=".flag{display:none!important}")
                await page.wait_for_timeout(400)
                box = await page.locator(selector).first.bounding_box()
                clip = {"x": 0, "y": max(box["y"] - 24, 0), "width": 880, "height": 550}
                save(await page.screenshot(full_page=True, clip=clip), OUT / f"study-thumb-{name}.webp", 840)
            await page.close()
        for width, height in ((1400, 900), (390, 844)):
            page = await browser.new_page(viewport={"width": width, "height": height}, color_scheme=theme, device_scale_factor=2)
            for stem in PRODUCT:
                await page.goto((STUDY / "product" / f"{stem}.html").as_uri())
                await page.add_style_tag(content=".flag{display:none!important}")
                await page.wait_for_timeout(400)
                clip = {"x": 0, "y": 0, "width": width, "height": MAX}
                save(await page.screenshot(full_page=True, clip=clip), OUT / f"study-product-{stem}-{width}-{theme}.webp", 1400 if width == 1400 else 780)
            await page.close()


async def main():
    OUT.mkdir(parents=True, exist_ok=True)
    async with async_playwright() as p:
        browser = await p.chromium.launch()
        await render(browser)
        await browser.close()
    print(len(list(OUT.glob("study-*.webp"))), "files in", OUT.relative_to(STUDY.parent))


if __name__ == "__main__":
    asyncio.run(main())
