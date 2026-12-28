"""Render the real pixels of the mark at small sizes, the mark as a picture for a profile, and the share image.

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
intersection over union of the filled areas at 790 px (the whole drawing, the camera, the front
of the camera, the ostrich; written into foundations.html between their markers), the node and byte counts of the old trace (system/mark/source/
trace.svg) and of the redraw. It writes px/overlap.png, px/original.png and px/old-trace.png, and
the camera alone: px/camera-original.png, px/camera.png, px/camera-overlap.png.
--before FILE renders the camera of an earlier mark.svg to px/camera-before.png and prints its
overlap; that picture is kept by hand, for the comparison on the identity section.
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
    ("mark.svg", 96, "mark-96"), ("mark.svg", 48, "mark-48"),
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
    # A profile shows a PNG, and no SVG.
    raster("mark.svg", 512).save(MARK / "mark.png", optimize=True)
    print("mark.png")


def segments(d):
    import mark
    return mark.segments(d)


SIZE = 790                      # the owner's bitmap
CAMERA_BOX = (22, 6, 76, 38)    # the camera in tile units, for the pictures of the camera alone
CAMERA_ZONE = (-37, 12, -11.5, 8.5)   # the camera in its own frame: u from, u to, v from, v to
FRONT_FROM = -5                 # the front of the camera: u from here on


def _original():
    import numpy as np
    src = MARK / "source" / "original-790.png"
    alpha = np.asarray(Image.open(src).convert("RGBA"))[..., 3] / 255
    orig = 1 - alpha                               # the drawing is cut out of the tile
    yy, xx = np.mgrid[0:SIZE, 0:SIZE] + 0.5
    r = SIZE * 0.025                               # outside the rounded corners of the tile there is nothing
    cx, cy = np.clip(xx, r, SIZE - r), np.clip(yy, r, SIZE - r)
    inside = (xx - cx) ** 2 + (yy - cy) ** 2 <= r * r
    orig[~inside] = 0
    return orig > 0.5, xx, yy, inside


def _filled(d):
    import numpy as np
    svg = f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 96 96"><rect width="96" height="96"/><path fill="#fff" d="{d}"/></svg>'
    png = cairosvg.svg2png(bytestring=svg.encode(), output_width=SIZE, output_height=SIZE)
    return np.asarray(Image.open(io.BytesIO(png)).convert("L")) / 255 > 0.5


def _zones(xx, yy):
    """The camera and its front, as masks: boxes in the camera frame of tools/mark.py."""
    import mark
    c, s = mark.axis()
    x, y = xx / SIZE * 96 - mark.L[0], yy / SIZE * 96 - mark.L[1]
    u, v = x * c + y * s, -x * s + y * c
    u0, u1, v0, v1 = CAMERA_ZONE
    camera = (u > u0) & (u < u1) & (v > v0) & (v < v1)
    return camera, camera & (u > FRONT_FROM)


def _iou(a, b, zone=None):
    if zone is None:
        return (a & b).sum() / (a | b).sum()
    return (a & b & zone).sum() / ((a | b) & zone).sum()


def _difference(a, b):
    """Grey where both are filled, night: only the original, violet: only the redraw."""
    import numpy as np
    import mark
    c = mark.COLOURS
    rgb = lambda h: tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))
    img = np.zeros((SIZE, SIZE, 3), np.uint8)
    img[:] = rgb(c["white"])
    img[a & b] = (np.array(rgb(c["night"])) * 0.18 + np.array(rgb(c["white"])) * 0.82).astype(np.uint8)
    img[b & ~a] = rgb(c["night"])
    img[a & ~b] = rgb(c["violet"])
    return Image.fromarray(img)


def _camera_crop(img, name):
    k = SIZE / 96
    x0, y0, x1, y1 = CAMERA_BOX
    box = tuple(round(t * k) for t in (x0, y0, x1, y1))
    img.crop(box).resize(((x1 - x0) * 12, (y1 - y0) * 12), Image.LANCZOS).save(PX / f"{name}.png", optimize=True)


def _tile_picture(a):
    """A filled area as the mark: white on the violet tile."""
    import numpy as np
    import mark
    c = mark.COLOURS
    rgb = lambda h: tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))
    img = np.zeros((SIZE, SIZE, 3), np.uint8)
    img[:] = rgb(c["violet"])
    img[a] = rgb(c["white"])
    return Image.fromarray(img)


def before(svg_file):
    import re
    orig, xx, yy, _ = _original()
    camera, front = _zones(xx, yy)
    d = re.search(r'<path[^>]* d="([^"]+)"', Path(svg_file).read_text()).group(1)
    a = _filled(d)
    print(f"before: {_iou(a, orig):.3f} (all), {_iou(a, orig, camera):.3f} (camera), {_iou(a, orig, front):.3f} (front of the camera); "
          f"{segments(d)} nodes, {len(Path(svg_file).read_bytes())} bytes")
    _camera_crop(_tile_picture(a), "camera-before")
    print("px/camera-before.png")


def overlap():
    import re
    import numpy as np
    import mark
    orig, xx, yy, inside = _original()
    camera, front = _zones(xx, yy)
    d = mark.d_of(mark.drawing())
    a = _filled(d)
    bird = _filled(mark.d_of(mark.bird()))
    head = yy / SIZE * 96 > mark.BIRD[5][1] - mark.G / 2          # everything from the top of the head down
    iou = {"iou-all": _iou(a, orig), "iou-camera": _iou(a, orig, camera), "iou-front": _iou(a, orig, front),
           "iou-bird": _iou(bird, orig & head, head)}
    print(f"intersection over union: {iou['iou-all']:.3f} (all), {iou['iou-camera']:.3f} (camera), "
          f"{iou['iou-front']:.3f} (front of the camera, u > {FRONT_FROM}), {iou['iou-bird']:.3f} (ostrich)")
    # the page shows these figures between markers, so that they cannot go stale
    page = mark.FRAGMENT.read_text()
    for name, v in iou.items():
        page = mark.inject(page, name, f"{v:.3f}", inline=True, by="tools/mark_px.py")
    mark.FRAGMENT.write_text(page)
    old_file = MARK / "source" / "trace.svg"
    old = old_file.read_text() if old_file.exists() else ""
    old_d = " ".join(re.findall(r' d="([^"]+)"', old))
    print(f"old trace: {segments(old_d)} nodes, {len(old.encode())} bytes (source/trace.svg)")
    glyph = (MARK / "glyph.svg").read_text()
    print(f"redraw:    {segments(d)} nodes, {len(glyph.encode())} bytes (glyph.svg), {len((MARK / 'mark.svg').read_bytes())} bytes (mark.svg)")
    diff = _difference(a, orig)
    diff.resize((480, 480), Image.LANCZOS).save(PX / "overlap.png", optimize=True)
    _camera_crop(diff, "camera-overlap")
    _camera_crop(_tile_picture(orig), "camera-original")
    _camera_crop(_tile_picture(a), "camera")
    # the original with its drawing in white and its corners clear, as it would sit on a page
    c = mark.COLOURS
    rgb = lambda h: tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))
    src = MARK / "source" / "original-790.png"
    ground = Image.new("RGBA", (SIZE, SIZE), rgb(c["white"]) + (255,))
    pic = Image.alpha_composite(ground, Image.open(src).convert("RGBA"))
    pic.putalpha(Image.fromarray((inside * 255).astype(np.uint8)))
    pic.resize((480, 480), Image.LANCZOS).save(PX / "original.png", optimize=True)
    if old_file.exists():
        cairosvg.svg2png(url=str(old_file), write_to=str(PX / "old-trace.png"), output_width=480, output_height=480)
    print("px/overlap.png, px/original.png, px/old-trace.png, px/camera-original.png, px/camera.png, px/camera-overlap.png")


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
    if "--before" in sys.argv:
        before(sys.argv[sys.argv.index("--before") + 1])
        sys.exit(0)
    views()
    if "--overlap" in sys.argv:
        overlap()
    if "--share" in sys.argv:
        share()
