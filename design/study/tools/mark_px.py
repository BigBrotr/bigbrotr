"""Render the real pixels of the mark at small sizes, and the share image.

Run from the design/ folder, after study/tools/mark.py:

    uv run --with cairosvg --with pillow study/tools/mark_px.py
    uv run --with cairosvg --with pillow --with playwright study/tools/mark_px.py --share
    uv run --with cairosvg --with pillow --with numpy --with fonttools --with skia-pathops --with uharfbuzz \
        study/tools/mark_px.py --overlap

Each pixel view is the SVG rasterised at its real size (cairo, the same anti-aliasing class as a
browser), then enlarged with nearest-neighbour so that one screen pixel becomes one square.
A hairline grid separates the squares. Output: study/system/mark/px/<form>-<size>.png.
--share also renders share.html to share.png (1200 x 630) with headless Chromium.
--overlap measures the redraw against the owner's bitmap (system/mark/source/original-790.png):
intersection over union of the filled areas at 790 px, the node and byte counts of the old trace
(../brand/svg/glyph.svg) and of the redraw, and writes px/overlap.png, px/original.png and
px/old-trace.png for the identity section.
"""
import io
import sys
from pathlib import Path

import cairosvg
from PIL import Image

sys.path.insert(0, str(Path(__file__).resolve().parent))

MARK = Path(__file__).resolve().parents[1] / "system" / "mark"
PX = MARK / "px"
VIEW = 192                       # every enlarged view is 192 x 192 screen pixels
GRID_LINE = (0, 0, 0, 38)        # the hairline between pixels: black at 15 % opacity

# (source file, real size in pixels, output name)
VIEWS = [
    ("mark.svg", 32, "mark-32"), ("mark.svg", 24, "mark-24"), ("mark.svg", 16, "mark-16"),
    ("small.svg", 32, "small-32"), ("small.svg", 24, "small-24"), ("small.svg", 16, "small-16"),
    ("small-16.svg", 16, "small16-16"), ("small-16.svg", 12, "small16-12"),
    ("small-white.svg", 32, "small-white-32"), ("small-16-white.svg", 16, "small16-white-16"),
    ("small-night.svg", 32, "small-night-32"), ("small-16-night.svg", 16, "small16-night-16"),
]


def raster(svg_file, size):
    png = cairosvg.svg2png(url=str(MARK / svg_file), output_width=size, output_height=size)
    return Image.open(io.BytesIO(png)).convert("RGBA")


def enlarge(img):
    n = img.width
    k = VIEW // n
    big = img.resize((n * k, n * k), Image.NEAREST)
    grid = Image.new("RGBA", big.size, (0, 0, 0, 0))
    px = grid.load()
    for i in range(1, n):
        for t in range(big.height):
            px[i * k, t] = GRID_LINE
            px[t, i * k] = GRID_LINE
    return Image.alpha_composite(big, grid)


def views():
    PX.mkdir(exist_ok=True)
    for src, size, name in VIEWS:
        enlarge(raster(src, size)).save(PX / f"{name}.png", optimize=True)
        print(f"px/{name}.png")


def segments(d):
    """Count the segments (nodes) of an SVG path: arguments per segment for each command."""
    import re
    per = dict(m=2, l=2, h=1, v=1, c=6, s=4, q=4, t=2, a=7, z=0)
    n, cmd = 0, None
    for tok in re.findall(r"[A-Za-z]|-?[\d.]+(?:e-?\d+)?", d):
        if tok.isalpha():
            cmd = tok.lower()
            if cmd == "z":
                n += 1
            count = 0
            continue
        count += 1
        if per[cmd] and count % per[cmd] == 0:
            n += 1
    return n


def overlap():
    import re
    import numpy as np
    size = 790
    src = MARK / "source" / "original-790.png"
    alpha = np.asarray(Image.open(src).convert("RGBA"))[..., 3] / 255
    orig = 1 - alpha                               # the drawing is cut out of the tile
    yy, xx = np.mgrid[0:size, 0:size] + 0.5
    r = size * 0.025                               # outside the rounded corners of the tile there is nothing
    cx, cy = np.clip(xx, r, size - r), np.clip(yy, r, size - r)
    orig[(xx - cx) ** 2 + (yy - cy) ** 2 > r * r] = 0
    import mark
    d = mark.d_of(mark.drawing())
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 96"><rect width="96" height="96"/><path fill="#fff" d="{d}"/></svg>'
    new = np.asarray(Image.open(io.BytesIO(cairosvg.svg2png(bytestring=svg.encode(), output_width=size, output_height=size))).convert("L")) / 255
    a, b = new > 0.5, orig > 0.5
    iou = (a & b).sum() / (a | b).sum()
    lx, ly = mark.L
    zone = ((xx / size * 96 - lx) ** 2 + (yy / size * 96 - ly) ** 2) <= (mark.HOUSING + 1.5) ** 2
    iou_out = (a & b & ~zone).sum() / ((a | b) & ~zone).sum()
    old_file = MARK.parents[2] / "brand" / "svg" / "glyph.svg"
    old = old_file.read_text() if old_file.exists() else ""
    old_d = " ".join(re.findall(r' d="([^"]+)"', old))
    print(f"intersection over union: {iou:.3f} (all), {iou_out:.3f} (outside the lens zone, r {mark.HOUSING + 1.5} around L)")
    print(f"old trace: {segments(old_d)} nodes, {len(old.encode())} bytes (glyph.svg)")
    glyph = (MARK / "glyph.svg").read_text()
    print(f"redraw:    {segments(d)} nodes, {len(glyph.encode())} bytes (glyph.svg)")
    # the difference picture: grey where both are filled, night: only the original, violet: only the redraw
    c = mark.COLOURS
    rgb = lambda h: tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))
    img = np.zeros((size, size, 3), np.uint8)
    img[:] = rgb(c["white"])
    img[a & b] = (np.array(rgb(c["night"])) * 0.18 + np.array(rgb(c["white"])) * 0.82).astype(np.uint8)
    img[b & ~a] = rgb(c["night"])
    img[a & ~b] = rgb(c["violet"])
    Image.fromarray(img).resize((480, 480), Image.LANCZOS).save(PX / "overlap.png", optimize=True)
    # the original with its drawing in white and its corners clear, as it would sit on a page
    ground = Image.new("RGBA", (size, size), rgb(c["white"]) + (255,))
    pic = Image.alpha_composite(ground, Image.open(src).convert("RGBA"))
    inside = (xx - cx) ** 2 + (yy - cy) ** 2 <= r * r
    pic.putalpha(Image.fromarray((inside * 255).astype(np.uint8)))
    pic.resize((480, 480), Image.LANCZOS).save(PX / "original.png", optimize=True)
    if old_file.exists():
        cairosvg.svg2png(url=str(old_file.parent / "mark.svg"), write_to=str(PX / "old-trace.png"), output_width=480, output_height=480)
    print("px/overlap.png, px/original.png, px/old-trace.png")


def share():
    from playwright.sync_api import sync_playwright
    with sync_playwright() as p:
        b = p.chromium.launch()
        page = b.new_page(viewport={"width": 1200, "height": 630})
        page.goto((MARK / "share.html").as_uri())
        page.wait_for_timeout(400)
        page.screenshot(path=str(MARK / "share.png"))
        b.close()
    print("share.png")


if __name__ == "__main__":
    views()
    if "--overlap" in sys.argv:
        overlap()
    if "--share" in sys.argv:
        share()
