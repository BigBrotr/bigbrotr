"""Render the screenshots that the READMEs show.

    uv run --with playwright --with pillow python3 system/screens.py screens
    uv run --with playwright --with pillow python3 system/screens.py screens --study    # only the specimen

Writes WebP files:
    style-<page>-<section>.webp        each section of the design-system pages, light theme
    style-index-cover-{light,dark}.webp the cover of the design-system overview
    preview-<page>.webp                the top of each product preview page, light theme
    preview-<page>-dark.webp           the same, dark theme (map and how-it-works only)
    plan-<section>.webp                each section of the plan page, light theme
    plan-deliverables-<section>.webp   each section of the deliverables page, light theme
    plan-review-<section>.webp         each section of the design review page, light theme
    social-card.webp                   brand/png/social-card.png, for the README header
    study-<page>-<section>.webp        chosen sections of the product design specimen, light theme (the top 2000 px)
    study-index-cover-{light,dark}.webp the cover of the specimen
    study-thumb-<page>.webp            the pictures of the page cards on the specimen overview
    study-product-<page>-<width>-<theme>.webp  the event, relay and status pages at 1400 and 390 px, light and dark
"""
import asyncio
import io
import sys
from pathlib import Path

from PIL import Image
from playwright.async_api import async_playwright

R = Path(__file__).resolve().parents[1]
FLAT = (".topbar{position:static!important} body::before{display:none!important} .side{position:static!important;height:auto!important}"
        " main section.s{padding:40px 40px 32px!important;margin-top:0!important;border-top:none!important;background:var(--paper)}")
STYLE = ["index", "foundations", "components", "data", "terminal", "web", "docs"]
STUDY = {"index": ["one"], "foundations": ["identity", "colour", "type", "lens"], "terminal": ["three", "messages"],
         "data": ["forms", "palette"], "docs": ["reference"], "names": ["vocabulary", "changes"]}
STUDY_PRODUCT = ["event", "relay", "status"]
STUDY_MAX = 2000   # CSS px: a screenshot shows the top of a long section or page
# the pictures of the page cards on the specimen overview: the file, and the CSS selector of the part to show
STUDY_THUMBS = {"foundations": ("foundations.html", "#identity .id-cons"), "terminal": ("terminal.html", "#three"),
                "web": ("product/event.html", "main"), "data": ("data.html", "#forms .chart"),
                "docs": ("product/api-docs.html", "main"), "names": ("names.html", "#vocabulary")}
STUDY_FLAT = ".flag{display:none!important} .sec,.doc section{margin-top:0!important;border-top:none!important;padding:32px 0 24px!important}"
PREVIEW = ["index", "product", "system", "collect", "flow", "data", "config", "census",
           "cli", "web", "api", "deploy", "code", "roadmap", "choices"]


def save(png, path, width=None):
    im = Image.open(io.BytesIO(png)).convert("RGB")
    if width and im.width > width:
        im = im.resize((width, round(im.height * width / im.width)), Image.LANCZOS)
    im.save(path, "WEBP", quality=86, method=6)


async def study(browser, out):
    """The product design specimen: a chosen set of sections, and three product pages in two widths and two themes."""
    for theme in ("light", "dark"):
        page = await browser.new_page(viewport={"width": 1400, "height": 900}, color_scheme=theme, device_scale_factor=2)
        await page.goto((R / "study" / "index.html").as_uri())
        await page.add_style_tag(content=STUDY_FLAT)
        await page.wait_for_timeout(400)
        save(await page.locator(".hero").screenshot(), out / f"study-index-cover-{theme}.webp", 1600)
        if theme == "light":
            for name, sections in STUDY.items():
                await page.goto((R / "study" / f"{name}.html").as_uri())
                await page.add_style_tag(content=STUDY_FLAT)
                await page.wait_for_timeout(500)
                for sid in sections:
                    box = await page.locator(f"main section#{sid}").bounding_box()
                    clip = {"x": 0, "y": box["y"], "width": 1400, "height": min(box["height"], STUDY_MAX)}
                    save(await page.screenshot(full_page=True, clip=clip), out / f"study-{name}-{sid}.webp", 1600)
        await page.close()
        if theme == "light":
            page = await browser.new_page(viewport={"width": 880, "height": 550}, color_scheme=theme, device_scale_factor=1)
            for name, (file, selector) in STUDY_THUMBS.items():
                await page.goto((R / "study" / file).as_uri())
                await page.add_style_tag(content=".flag{display:none!important}")
                await page.wait_for_timeout(400)
                box = await page.locator(selector).first.bounding_box()
                clip = {"x": 0, "y": max(box["y"] - 24, 0), "width": 880, "height": 550}
                save(await page.screenshot(full_page=True, clip=clip), out / f"study-thumb-{name}.webp", 840)
            await page.close()
        for width, height in ((1400, 900), (390, 844)):
            page = await browser.new_page(viewport={"width": width, "height": height}, color_scheme=theme, device_scale_factor=2)
            for stem in STUDY_PRODUCT:
                await page.goto((R / "study" / "product" / f"{stem}.html").as_uri())
                await page.add_style_tag(content=".flag{display:none!important}")
                await page.wait_for_timeout(400)
                clip = {"x": 0, "y": 0, "width": width, "height": STUDY_MAX}
                save(await page.screenshot(full_page=True, clip=clip), out / f"study-product-{stem}-{width}-{theme}.webp", 1400 if width == 1400 else 780)
            await page.close()


async def main(out):
    out.mkdir(parents=True, exist_ok=True)
    async with async_playwright() as p:
        browser = await p.chromium.launch()
        for theme in ("light", "dark"):
            page = await browser.new_page(viewport={"width": 1440, "height": 900}, color_scheme=theme, device_scale_factor=2)
            for name in STYLE:
                await page.goto((R / "style" / f"{name}.html").as_uri())
                await page.add_style_tag(content=FLAT + " .recdot.blink{animation:none!important}")
                await page.wait_for_timeout(500)
                if name == "index":
                    save(await page.locator(".cover").screenshot(), out / f"style-index-cover-{theme}.webp", 1600)
                if theme == "dark":
                    continue
                for sec in await page.locator("main section.s[id]").all():
                    sid = await sec.get_attribute("id")
                    save(await sec.screenshot(), out / f"style-{name}-{sid}.webp", 1600)
            if theme == "light":
                for name, prefix in (("index", "plan"), ("deliverables", "plan-deliverables"), ("review", "plan-review")):
                    await page.goto((R / "plan" / f"{name}.html").as_uri())
                    await page.add_style_tag(content=FLAT)
                    await page.wait_for_timeout(400)
                    for sec in await page.locator("main section.s[id]").all():
                        sid = await sec.get_attribute("id")
                        save(await sec.screenshot(), out / f"{prefix}-{sid}.webp", 1600)
            for name in PREVIEW:
                if theme == "dark" and name not in ("index", "system"):
                    continue
                await page.goto((R / "preview" / f"{name}.html").as_uri())
                await page.wait_for_timeout(400)
                suffix = "-dark" if theme == "dark" else ""
                save(await page.screenshot(), out / f"preview-{name}{suffix}.webp", 1440)
            await page.close()
        await study(browser, out)
        await browser.close()
    Image.open(R / "brand/png/social-card.png").convert("RGB").save(out / "social-card.webp", "WEBP", quality=90)
    print(len(list(out.glob("*.webp"))), "files in", out)


async def only_study(out):
    out.mkdir(parents=True, exist_ok=True)
    async with async_playwright() as p:
        browser = await p.chromium.launch()
        await study(browser, out)
        await browser.close()
    print(len(list(out.glob("study-*.webp"))), "study files in", out)


if __name__ == "__main__":
    asyncio.run((only_study if "--study" in sys.argv else main)(Path(sys.argv[1])))
