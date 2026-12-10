"""Render the share image: brand/social/card.html to brand/png/social-card.png (1200 x 630).

Run: uv run --with playwright python3 brand/tools/card.py   (from the design/ folder)
"""
from pathlib import Path

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]

with sync_playwright() as p:
    browser = p.chromium.launch()
    page = browser.new_page(viewport={"width": 1200, "height": 630})
    page.goto((ROOT / "social" / "card.html").as_uri())
    page.wait_for_timeout(400)
    page.screenshot(path=str(ROOT / "png" / "social-card.png"))
    browser.close()
print("png/social-card.png")
