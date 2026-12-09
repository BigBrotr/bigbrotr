"""Build every BigBrotr brand file from one source: the vector trace of the original logo.

Run: uv run --with fonttools brand/tools/build.py   (from the repository root)

Source: brand/source/trace-paths.txt, the potrace output of the original drawing
(brand/source/original-logo-790.png): first line the potrace transform, then five paths.
Paths 0-3 are the camera (hood, body, lens, mount), path 4 is the ostrich (head and neck,
with the eye as a hole). Every colour comes from COLOURS below, which mirrors system/tokens.css.
"""
from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "svg"
COLOURS = {
    "violet": "#5B2391",   # the logo tile, sampled from the original and cleaned
    "cream": "#F7F3EC",    # the drawing
    "night": "#140D1F",    # dark ground
    "ink": "#1A1424",      # one-colour on light
    "white": "#FFFFFF",    # one-colour on dark or on photos
}
SIZE = 3160                # the trace's own coordinate space (790 px original x 4)
RADIUS = 80                # the original tile's corner: 16-20 px of 790, measured on its alpha channel

lines = (ROOT / "source" / "trace-paths.txt").read_text().split("\n")
TRANSFORM, PATHS = lines[0], [l for l in lines[1:] if l.strip()]
CAMERA, BIRD = PATHS[:4], PATHS[4:]
# bounding boxes in the 3160 space, measured on the trace
CAMERA_BOX = (880, 324, 2380, 1152)


def drawing(paths, fill):
    body = "".join(f'<path d="{d}"/>' for d in paths)
    return f'<g transform="{TRANSFORM}" fill="{fill}">{body}</g>'


def svg(view, inner, title):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}" role="img" aria-label="{title}">'
            f'<title>{title}</title>{inner}</svg>\n')


def tile(ground):
    return f'<rect width="{SIZE}" height="{SIZE}" rx="{RADIUS}" fill="{ground}"/>'


def camera_tile(ground, fg):
    """The small cut: the original camera, centred and enlarged in the tile."""
    x0, y0, x1, y1 = CAMERA_BOX
    w, h = x1 - x0, y1 - y0
    scale = (SIZE * 0.78) / w
    tx = (SIZE - w * scale) / 2 - x0 * scale
    ty = (SIZE - h * scale) / 2 - y0 * scale
    return tile(ground) + f'<g transform="translate({tx:.1f} {ty:.1f}) scale({scale:.4f})">{drawing(CAMERA, fg)}</g>'


def wordmark(text, font_path, weight, fill, size=1000):
    """The name, outlined from the font so it never depends on an installed face."""
    font = TTFont(font_path)
    font = instancer.instantiateVariableFont(font, {"wght": weight, "opsz": 96, "wdth": 100}, inplace=False) \
        if "fvar" in font else font
    glyphs, cmap = font.getGlyphSet(), font.getBestCmap()
    upm = font["head"].unitsPerEm
    scale = size / upm
    x, out = 0.0, []
    hmtx = font["hmtx"]
    for ch in text:
        name = cmap[ord(ch)]
        pen = SVGPathPen(glyphs)
        glyphs[name].draw(TransformPen(pen, (scale, 0, 0, -scale, x, size * 0.8)))
        if pen.getCommands():
            out.append(f'<path d="{pen.getCommands()}"/>')
        x += hmtx[name][0] * scale
    return f'<g fill="{fill}">{"".join(out)}</g>', x, size


def main():
    OUT.mkdir(exist_ok=True)
    full = f"0 0 {SIZE} {SIZE}"
    files = {
        # the logo on its tile
        "mark.svg": svg(full, tile(COLOURS["violet"]) + drawing(PATHS, COLOURS["cream"]), "BigBrotr"),
        "mark-cream.svg": svg(full, tile(COLOURS["cream"]) + drawing(PATHS, COLOURS["violet"]), "BigBrotr"),
        "mark-night.svg": svg(full, tile(COLOURS["night"]) + drawing(PATHS, COLOURS["cream"]), "BigBrotr"),
        # the drawing alone, no tile
        "glyph.svg": svg("760 220 1720 2940", drawing(PATHS, "currentColor"), "BigBrotr"),
        "glyph-ink.svg": svg("760 220 1720 2940", drawing(PATHS, COLOURS["ink"]), "BigBrotr"),
        "glyph-white.svg": svg("760 220 1720 2940", drawing(PATHS, COLOURS["white"]), "BigBrotr"),
        # the small cut for 32 px and below
        "camera.svg": svg(full, camera_tile(COLOURS["violet"], COLOURS["cream"]), "BigBrotr"),
        "camera-cream.svg": svg(full, camera_tile(COLOURS["cream"], COLOURS["violet"]), "BigBrotr"),
        "camera-night.svg": svg(full, camera_tile(COLOURS["night"], COLOURS["cream"]), "BigBrotr"),
    }
    files["favicon.svg"] = files["camera.svg"]
    font = ROOT / "fonts" / "BricolageGrotesque[opsz,wdth,wght].ttf"
    for name, fill, ground in (("wordmark.svg", COLOURS["ink"], None), ("wordmark-cream.svg", COLOURS["cream"], None),
                               ("wordmark-violet.svg", COLOURS["violet"], None)):
        g, w, h = wordmark("BigBrotr", font, 750, fill)
        files[name] = svg(f"0 0 {w:.0f} {h:.0f}", g, "BigBrotr")
    # horizontal lockup: mark, name, tagline space reserved for HTML; the SVG holds mark + name
    g, w, h = wordmark("BigBrotr", font, 750, COLOURS["ink"])
    gap = 260
    lock = (f'<g transform="scale({h / SIZE:.4f})">{tile(COLOURS["violet"])}{drawing(PATHS, COLOURS["cream"])}</g>'
            f'<g transform="translate({h + gap} 0)">{g}</g>')
    files["lockup.svg"] = svg(f"0 0 {h + gap + w:.0f} {h:.0f}", lock, "BigBrotr")
    g, w, h = wordmark("BigBrotr", font, 750, COLOURS["cream"])
    lock = (f'<g transform="scale({h / SIZE:.4f})">{tile(COLOURS["violet"])}{drawing(PATHS, COLOURS["cream"])}</g>'
            f'<g transform="translate({h + gap} 0)">{g}</g>')
    files["lockup-cream.svg"] = svg(f"0 0 {h + gap + w:.0f} {h:.0f}", lock, "BigBrotr")
    for name, text in files.items():
        (OUT / name).write_text(text)
    print("\n".join(sorted(files)))


if __name__ == "__main__":
    main()
