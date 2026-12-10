"""Build every BigBrotr brand file from one drawing: the redraw of the original logo.

Run: uv run --with fonttools brand/tools/build.py   (from the design/ folder)

Source: the paths of study/system/mark/ (glyph.svg, small.svg, small-16.svg), which
study/tools/mark.py draws on a grid of 96 units from the owner's drawing
(brand/source/original-logo-790.png). Run that tool first when the drawing changes.
Every colour comes from COLOURS below; brand/README.md lists the values.
"""
import re
from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "svg"
MARK = ROOT.parent / "study" / "system" / "mark"
COLOURS = {
    "violet": "#5B2391",   # the logo tile, sampled from the original and cleaned
    "cream": "#F7F3EC",    # the drawing
    "night": "#140D1F",    # dark ground
    "ink": "#1A1424",      # one-colour on light
    "white": "#FFFFFF",    # one-colour on dark or on photos
}
RADIUS = 0.025             # the corner of the tile, as a share of its side: measured on the original


def source(name):
    """The view box and the path of a file of the redraw."""
    text = (MARK / name).read_text()
    return re.search(r'viewBox="([^"]+)"', text).group(1), re.search(r'<path[^>]* d="([^"]+)"', text).group(1)


GLYPH_VIEW, DRAWING = source("glyph.svg")       # the whole drawing, on the grid of 96
_, SMALL = source("small.svg")                  # the head and the camera, on a grid of 32
_, SMALL16 = source("small-16.svg")             # the same for 16 px, on a grid of 16


def svg(view, inner, title):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}" role="img" aria-label="{title}">'
            f'<title>{title}</title>{inner}</svg>\n')


def tiled(side, d, ground, fg):
    r = f"{side * RADIUS:g}"
    return f'<rect width="{side}" height="{side}" rx="{r}" fill="{ground}"/><path fill="{fg}" d="{d}"/>'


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
    c = COLOURS
    files = {
        # the logo on its tile
        "mark.svg": svg("0 0 96 96", tiled(96, DRAWING, c["violet"], c["cream"]), "BigBrotr"),
        "mark-cream.svg": svg("0 0 96 96", tiled(96, DRAWING, c["cream"], c["violet"]), "BigBrotr"),
        "mark-night.svg": svg("0 0 96 96", tiled(96, DRAWING, c["night"], c["cream"]), "BigBrotr"),
        # the drawing alone, no tile
        "glyph.svg": svg(GLYPH_VIEW, f'<path fill="currentColor" d="{DRAWING}"/>', "BigBrotr"),
        "glyph-ink.svg": svg(GLYPH_VIEW, f'<path fill="{c["ink"]}" d="{DRAWING}"/>', "BigBrotr"),
        "glyph-white.svg": svg(GLYPH_VIEW, f'<path fill="{c["white"]}" d="{DRAWING}"/>', "BigBrotr"),
        # the small cut for 47 px and below: the head and the camera
        "camera.svg": svg("0 0 32 32", tiled(32, SMALL, c["violet"], c["cream"]), "BigBrotr"),
        "camera-cream.svg": svg("0 0 32 32", tiled(32, SMALL, c["cream"], c["violet"]), "BigBrotr"),
        "camera-night.svg": svg("0 0 32 32", tiled(32, SMALL, c["night"], c["cream"]), "BigBrotr"),
        # the 16 px cut
        "favicon.svg": svg("0 0 16 16", tiled(16, SMALL16, c["violet"], c["cream"]), "BigBrotr"),
    }
    font = ROOT / "fonts" / "BricolageGrotesque[opsz,wdth,wght].ttf"
    for name, fill, ground in (("wordmark.svg", COLOURS["ink"], None), ("wordmark-cream.svg", COLOURS["cream"], None),
                               ("wordmark-violet.svg", COLOURS["violet"], None)):
        g, w, h = wordmark("BigBrotr", font, 750, fill)
        files[name] = svg(f"0 0 {w:.0f} {h:.0f}", g, "BigBrotr")
    # horizontal lockup: the mark and the name
    gap = 260
    for name, fill in (("lockup.svg", c["ink"]), ("lockup-cream.svg", c["cream"])):
        g, w, h = wordmark("BigBrotr", font, 750, fill)
        lock = (f'<g transform="scale({h / 96:g})">{tiled(96, DRAWING, c["violet"], c["cream"])}</g>'
                f'<g transform="translate({h + gap} 0)">{g}</g>')
        files[name] = svg(f"0 0 {h + gap + w:.0f} {h:.0f}", lock, "BigBrotr")
    for name, text in files.items():
        (OUT / name).write_text(text)
    print("\n".join(sorted(files)))


if __name__ == "__main__":
    main()
