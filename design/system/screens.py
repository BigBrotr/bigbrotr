"""Render the screenshots that the READMEs show.

    uv run --with playwright --with pillow python3 system/screens.py screens

Writes WebP files:
    style-<page>-<section>.webp        each section of the design-system pages, light theme
    style-index-cover-{light,dark}.webp the cover of the design-system overview
    preview-<page>.webp                the top of each product preview page, light theme
    preview-<page>-dark.webp           the same, dark theme (map and how-it-works only)
    plan-<section>.webp                each section of the plan page, light theme
    plan-deliverables-<section>.webp   each section of the deliverables page, light theme
    plan-review-<section>.webp         each section of the design review page, light theme
    social-card.webp                   brand/png/social-card.png, for the README header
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
PREVIEW = ["index", "product", "system", "collect", "flow", "data", "config", "census",
           "cli", "web", "api", "deploy", "code", "roadmap", "choices"]


def save(png, path, width=None):
    im = Image.open(io.BytesIO(png)).convert("RGB")
    if width and im.width > width:
        im = im.resize((width, round(im.height * width / im.width)), Image.LANCZOS)
    im.save(path, "WEBP", quality=86, method=6)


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
        await browser.close()
    Image.open(R / "brand/png/social-card.png").convert("RGB").save(out / "social-card.webp", "WEBP", quality=90)
    print(len(list(out.glob("*.webp"))), "files in", out)


if __name__ == "__main__":
    asyncio.run(main(Path(sys.argv[1])))
