"""signs.py: the one source of the drawn signs of the product.

The signs: the lens in four forms, the three marks of a message, four arrows and a star.
Each sign is drawn here once, on a box of 12 units (y goes down). Beside text of 13 to 16 px,
1 unit is 1 px. Every sign is a filled outline: strokes are expanded to outlines, so that the
SVG symbol and the font glyph are the same outline.

Run from the design/ folder (the drawing needs skia-pathops, the fonts need fontTools):

    uv run --with fonttools --with brotli --with skia-pathops study/tools/signs.py           write the outputs
    uv run --with fonttools --with brotli --with skia-pathops study/tools/signs.py --check   exit 1 if one is stale

Writes:
    study/system/signs.svg                       the sheet of symbols <symbol id="s-NAME" viewBox="0 0 12 12">
    study/system/fonts/BigBrotrSigns.woff2       the signs for the text face (1 unit = 1/14 em), and the Delta
    study/system/fonts/BigBrotrSignsMono.woff2   the signs for the mono face (1 unit = 0.062 em, advance 0.5 em)

The other tools import this file. The import needs only the standard library: it reads signs.svg.
    SIGNS                      name -> path data
    sheet()                    the inline sheet, once per page, between <!-- signs --> and <!-- /signs -->
    use(name, extra_class)     an inline sign in a page
    chart_use(name, cx, cy)    a sign inside the SVG of a chart, centred on cx, cy
    lint(html)                 the problems of a page (a list of strings)
"""
import math
import re
import sys
from pathlib import Path

STUDY = Path(__file__).resolve().parents[1]
SHEET = STUDY / "system" / "signs.svg"
FONTS = STUDY / "system" / "fonts"
ATKINSON_SRC = FONTS / "src" / "AtkinsonHyperlegibleNext-wght.ttf"

# The lens form that each state class selects. The form is chosen in the HTML, the colour in signs.css.
STATE_FORM = {"ok": "lens-full", "part": "lens-half", "open": "lens-half",
              "none": "lens-ring", "down": "lens-ring", "off": "lens-ring", "plain": "lens-ring",
              "unknown": "lens-dots"}

# The code point of each sign in the two fonts.
CODEPOINTS = {"lens-full": 0x25CF, "lens-half": 0x25D0, "lens-ring": 0x25CB, "lens-dots": 0x25CC,
              "mark-ok": 0x2713, "mark-err": 0x2717,
              "arrow-left": 0x2190, "arrow-up": 0x2191, "arrow-right": 0x2192, "arrow-down": 0x2193,
              "star": 0x2605}
DELTA = 0x0394

# ---------------------------------------------------------------- the drawing (sign units, y down)
LENS_R = 5          # the disc
RING_IN = 3.5       # the inner edge of the ring: the ring is 1.5 wide
# The dotted lens: 8 round dots of r 1. Their centres are on whole units (pixel corners at 1x), so each dot
# covers 4 pixels at 78 % and reads at 3:1 or more; on the 22.5 degree circle of r 4 a dot fell between pixels and
# 1 or 2 pixels per dot were strong enough. The centres are at r 4.47, at 26.6 and 63.4 degrees in each quarter.
DOT_R = 1
DOTS = [(10, 8), (8, 10), (4, 10), (2, 8), (2, 4), (4, 2), (8, 2), (10, 4)]
MARK_W = 1.8        # the stroke of the three marks
ARROW_W = 1.25      # the stroke of the arrows: the weight of the text face at 400 (stems of 1.1 px at 14 px)

# A polyline is a list of points; a sign is a list of parts: ("disc", cx, cy, r), ("stroke", width, points),
# ("poly", points), ("ring", r_out, r_in), ("halfdisc", r).
CHECK = [(2.25, 6.5), (4.75, 9), (9.75, 3)]
CROSS = [[(3.25, 3.25), (8.75, 8.75)], [(8.75, 3.25), (3.25, 8.75)]]
WARN_W = 2          # the stem of "!" is 2 wide: it falls on whole pixels, and one stem needs more weight than two
WARN_STEM = [(6, 2), (6, 6.75)]
WARN_DOT = (6, 9.75, 1)
# The arrow pointing right. The shaft is on y = 6.5, so a 1.25 stroke covers one pixel row at 1x.
ARROW = [[(1.75, 6.5), (10.25, 6.5)], [(6.75, 3), (10.25, 6.5), (6.75, 10)]]


def _mirror(points):
    """The same arrow pointing left: the shaft stays on the same row."""
    return [(12 - x, y) for x, y in points]


def _down(points):
    """The same arrow pointing down: x and y change places."""
    return [(y, x) for x, y in points]


def _up(points):
    return [(y, 12 - x) for x, y in points]


def _star(cx=6, cy=6.5, r_out=5.25, r_in=2.2):
    pts = []
    for i in range(10):
        r = r_out if i % 2 == 0 else r_in
        a = math.radians(-90 + 36 * i)
        pts.append((cx + r * math.cos(a), cy + r * math.sin(a)))
    return pts


DRAWING = {
    "lens-full": [("disc", 6, 6, LENS_R)],
    "lens-half": [("ring", LENS_R, RING_IN), ("halfdisc", LENS_R)],
    "lens-ring": [("ring", LENS_R, RING_IN)],
    "lens-dots": [("disc", x, y, DOT_R) for x, y in DOTS],
    "mark-ok": [("stroke", MARK_W, CHECK)],
    "mark-err": [("stroke", MARK_W, line) for line in CROSS],
    "mark-warn": [("stroke", WARN_W, WARN_STEM), ("disc",) + WARN_DOT],
    "arrow-right": [("stroke", ARROW_W, line) for line in ARROW],
    "arrow-down": [("stroke", ARROW_W, _down(line)) for line in ARROW],
    "arrow-left": [("stroke", ARROW_W, _mirror(line)) for line in ARROW],
    "arrow-up": [("stroke", ARROW_W, _up(line)) for line in ARROW],
    "star": [("poly", _star())],
}
ORDER = list(DRAWING)


def _outline(parts):
    """Expand the parts of one sign to one outline: a list of contours of ("L", p) and ("Q", c, p) segments."""
    import pathops

    def disc(cx, cy, r):
        """A circle of quadratic arcs; the control point sits where the two tangents meet."""
        n = 16 if r > 1.5 else 8     # 16 arcs: at most 0.0002 r from the true circle; 8 arcs: 0.003 r
        p = pathops.Path()
        t = 2 * math.pi / n
        rc = r / math.cos(t / 2)
        p.moveTo(cx + r, cy)
        for i in range(n):
            a0, a1 = t * i, t * (i + 1)
            am = (a0 + a1) / 2
            p.quadTo(cx + rc * math.cos(am), cy + rc * math.sin(am), cx + r * math.cos(a1), cy + r * math.sin(a1))
        p.close()
        return p

    def poly(pts):
        p = pathops.Path()
        p.moveTo(*pts[0])
        for q in pts[1:]:
            p.lineTo(*q)
        p.close()
        return p

    def stroke(width, pts):
        """A stroke with round caps and round joins: a disc on every point and a band on every segment."""
        h = width / 2
        out = [disc(x, y, h) for x, y in pts]
        for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
            dx, dy = x1 - x0, y1 - y0
            n = math.hypot(dx, dy)
            nx, ny = -dy / n * h, dx / n * h
            out.append(poly([(x0 + nx, y0 + ny), (x1 + nx, y1 + ny), (x1 - nx, y1 - ny), (x0 - nx, y0 - ny)]))
        return out

    paths = []
    for part in parts:
        kind = part[0]
        if kind == "disc":
            paths.append(disc(*part[1:]))
        elif kind == "ring":
            paths.append(pathops.op(disc(6, 6, part[1]), disc(6, 6, part[2]), pathops.PathOp.DIFFERENCE))
        elif kind == "halfdisc":
            paths.append(pathops.op(disc(6, 6, part[1]), poly([(6, -1), (13, -1), (13, 13), (6, 13)]),
                                    pathops.PathOp.DIFFERENCE))
        elif kind == "poly":
            paths.append(poly(part[1]))
        elif kind == "stroke":
            paths.extend(stroke(part[1], part[2]))
    result = pathops.Path()
    builder = pathops.OpBuilder(fix_winding=True, keep_starting_points=False)
    for p in paths:
        builder.add(p, pathops.PathOp.UNION)
    result = builder.resolve()

    def rd(v):
        v = round(v, 2)
        return 0.0 if v == 0 else v

    contours, cur, start = [], None, None
    for verb, pts in result.segments:
        if verb == "qCurveTo" and pts[-1] is None:
            # a closed contour of off-curve points only: the on-curve points are the midpoints
            offs = [(rd(x), rd(y)) for x, y in pts[:-1]]
            mid = [(rd((a[0] + b[0]) / 2), rd((a[1] + b[1]) / 2)) for a, b in zip(offs, offs[1:] + offs[:1])]
            start = mid[-1]
            cur = [("M", start)] + [("Q", c, e) for c, e in zip(offs, mid)]
            continue
        pts = [(rd(x), rd(y)) for x, y in pts]
        if verb == "moveTo":
            cur, start = [], pts[0]
            cur.append(("M", pts[0]))
        elif verb == "lineTo":
            cur.append(("L", pts[0]))
        elif verb == "qCurveTo":
            # a run of off-curve points with implied on-curve points between them
            offs, end = pts[:-1], pts[-1]
            for i, c in enumerate(offs):
                if i + 1 < len(offs):
                    nxt = offs[i + 1]
                    cur.append(("Q", c, (rd((c[0] + nxt[0]) / 2), rd((c[1] + nxt[1]) / 2))))
                else:
                    cur.append(("Q", c, end))
        elif verb == "curveTo":
            raise ValueError("a cubic curve in a sign: draw with lines, discs and strokes only")
        elif verb in ("closePath", "endPath"):
            if cur and cur[-1][0] == "L" and cur[-1][1] == start:
                cur.pop()
            contours.append(cur)
            cur = None
    return contours


def _fmt(v):
    s = f"{v:.2f}".rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s


def _path_data(contours):
    out = []
    for c in contours:
        for seg in c:
            if seg[0] == "M":
                out.append(f"M{_fmt(seg[1][0])} {_fmt(seg[1][1])}")
            elif seg[0] == "L":
                out.append(f"L{_fmt(seg[1][0])} {_fmt(seg[1][1])}")
            else:
                out.append(f"Q{_fmt(seg[1][0])} {_fmt(seg[1][1])} {_fmt(seg[2][0])} {_fmt(seg[2][1])}")
        out.append("Z")
    return "".join(out)


def _parse(d):
    """Path data written by _path_data back to contours (M, L, Q, Z only)."""
    contours, cur = [], None
    for cmd, args in re.findall(r"([MLQZ])([^MLQZ]*)", d):
        v = [float(x) for x in args.split()]
        if cmd == "M":
            cur = [("M", (v[0], v[1]))]
        elif cmd == "L":
            cur.append(("L", (v[0], v[1])))
        elif cmd == "Q":
            cur.append(("Q", (v[0], v[1]), (v[2], v[3])))
        else:
            contours.append(cur)
    return contours


def build_svg():
    """The sheet file. Each symbol is one path; it has no fill, so it takes the colour of the text."""
    lines = ['<svg xmlns="http://www.w3.org/2000/svg">',
             "<!-- The signs of BigBrotr. Generated by study/tools/signs.py. Do not edit. -->"]
    for name in ORDER:
        lines.append(f'<symbol id="s-{name}" viewBox="0 0 12 12"><path d="{_path_data(_outline(DRAWING[name]))}"/></symbol>')
    lines.append("</svg>")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- the fonts
TEXT_METRICS = {"upm": 1000, "unit": 1000 / 14, "advance": round(12 * 1000 / 14), "cx": 6 * 1000 / 14, "cy": 5 * 1000 / 14}
MONO_METRICS = {"upm": 1000, "unit": 62, "advance": 500, "cx": 250, "cy": 360}


def _family_metrics(path):
    from fontTools.ttLib import TTFont
    f = TTFont(path)
    h, o = f["hhea"], f["OS/2"]
    return {"ascent": h.ascent, "descent": h.descent, "lineGap": h.lineGap,
            "typoAscender": o.sTypoAscender, "typoDescender": o.sTypoDescender, "typoLineGap": o.sTypoLineGap,
            "winAscent": o.usWinAscent, "winDescent": o.usWinDescent, "xHeight": o.sxHeight, "capHeight": o.sCapHeight}


def _delta_glyph():
    """The Delta of the text face at weight 400, from the source font (the served subset has no Delta)."""
    from fontTools.ttLib import TTFont
    from fontTools.varLib.instancer import instantiateVariableFont
    from fontTools.pens.ttGlyphPen import TTGlyphPen
    src = instantiateVariableFont(TTFont(ATKINSON_SRC), {"wght": 400})
    name = src.getBestCmap()[DELTA]
    pen = TTGlyphPen(src.getGlyphSet())
    src.getGlyphSet()[name].draw(pen)
    return pen.glyph(), src["hmtx"][name][0]


def build_font(m, family, style_name, metrics_from, with_delta):
    from fontTools.fontBuilder import FontBuilder
    from fontTools.pens.ttGlyphPen import TTGlyphPen
    from fontTools.pens.reverseContourPen import ReverseContourPen

    fam = _family_metrics(metrics_from)
    names = {name: f"uni{CODEPOINTS[name]:04X}" for name in CODEPOINTS}
    order = [".notdef"] + [names[n] for n in ORDER if n in names]
    cmap = {CODEPOINTS[n]: names[n] for n in names}
    glyphs, advances = {}, {}

    empty = TTGlyphPen(None)
    glyphs[".notdef"], advances[".notdef"] = empty.glyph(), m["advance"]
    for name in ORDER:
        if name not in names:
            continue
        pen = TTGlyphPen(None)
        # y goes down in the drawing and up in the font, so the turn of every contour flips: reverse it back
        rpen = ReverseContourPen(pen)

        def pt(p):
            return (round(m["cx"] + (p[0] - 6) * m["unit"]), round(m["cy"] + (6 - p[1]) * m["unit"]))

        for contour in _parse(SIGNS_BUILT[name]):
            rpen.moveTo(pt(contour[0][1]))
            for seg in contour[1:]:
                if seg[0] == "L":
                    rpen.lineTo(pt(seg[1]))
                else:
                    rpen.qCurveTo(pt(seg[1]), pt(seg[2]))
            rpen.closePath()
        glyphs[names[name]] = pen.glyph()
        advances[names[name]] = m["advance"]
    if with_delta:
        g, adv = _delta_glyph()
        order.append("uni0394")
        cmap[DELTA] = "uni0394"
        glyphs["uni0394"], advances["uni0394"] = g, adv

    fb = FontBuilder(m["upm"], isTTF=True)
    fb.setupGlyphOrder(order)
    fb.setupCharacterMap(cmap)
    fb.setupGlyf(glyphs)
    glyf = fb.font["glyf"]
    metrics = {}
    for n in order:
        g = glyf[n]
        g.recalcBounds(glyf)
        metrics[n] = (advances[n], getattr(g, "xMin", 0))
    fb.setupHorizontalMetrics(metrics)
    fb.setupHorizontalHeader(ascent=fam["ascent"], descent=fam["descent"], lineGap=fam["lineGap"])
    fb.setupNameTable({"familyName": family, "styleName": style_name,
                       "copyright": "BigBrotr signs: drawn in study/tools/signs.py. The Delta comes from Atkinson "
                                    "Hyperlegible Next, Copyright 2020-2024 The Atkinson Hyperlegible Next Project Authors."
                       if with_delta else "BigBrotr signs: drawn in study/tools/signs.py.",
                       "licenseDescription": "SIL Open Font License, Version 1.1", "version": "Version 1.000",
                       "uniqueFontIdentifier": f"{family.replace(' ', '')}-{style_name}",
                       "psName": f"{family.replace(' ', '')}-{style_name}"})
    fb.setupOS2(sTypoAscender=fam["typoAscender"], sTypoDescender=fam["typoDescender"], sTypoLineGap=fam["typoLineGap"],
                usWinAscent=fam["winAscent"], usWinDescent=fam["winDescent"], sxHeight=fam["xHeight"],
                sCapHeight=fam["capHeight"], usWeightClass=400, fsSelection=0x40 | 0x80, achVendID="NONE", version=4,
                fsType=0)
    fb.setupPost()
    fb.setupHead(unitsPerEm=m["upm"], created=0, modified=0)
    fb.font["head"].created = fb.font["head"].modified = 3881174400   # 2027-01-01, fixed: the bytes do not change
    fb.font.recalcTimestamp = False
    import io
    fb.font.flavor = "woff2"
    buf = io.BytesIO()
    fb.font.save(buf)
    return buf.getvalue()


# ---------------------------------------------------------------- the API (standard library only)
def _read_sheet():
    if not SHEET.exists():
        return {}
    return dict(re.findall(r'<symbol id="s-([\w-]+)" viewBox="0 0 12 12"><path d="([^"]+)"/></symbol>', SHEET.read_text()))


SIGNS = _read_sheet()
SIGNS_BUILT = SIGNS     # replaced by the fresh drawing when this file runs as a script


def sheet():
    """The sheet to place once per page, right after <body>. It takes no space and assistive technology skips it."""
    symbols = "".join(f'<symbol id="s-{n}" viewBox="0 0 12 12"><path d="{d}"/></symbol>' for n, d in SIGNS.items())
    return ('<svg xmlns="http://www.w3.org/2000/svg" width="0" height="0" style="position:absolute" '
            f'aria-hidden="true" focusable="false">{symbols}</svg>')


def use(name, extra_class=""):
    """An inline sign. extra_class: "lens" for a lens, "ok", "warn" or "err" for the colour of a mark."""
    if name not in SIGNS:
        raise KeyError(f"no sign {name!r}")
    cls = "sign" + (f" {extra_class}" if extra_class else "")
    return (f'<svg class="{cls}" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true" focusable="false">'
            f'<use href="#s-{name}"/></svg>')


def state_sign(state_class):
    """The inline lens for the classes of a .state element (for example "ok" or "part w")."""
    classes = state_class.split()
    form = next((STATE_FORM[c] for c in classes if c in STATE_FORM), "lens-full")
    return use(form, "lens")


def chart_use(name, cx, cy, size=12, cls=""):
    """A sign inside the SVG of a chart, centred on cx, cy. The sheet of the page holds the symbol."""
    if name not in SIGNS:
        raise KeyError(f"no sign {name!r}")
    x, y = cx - size / 2, cy - size / 2
    c = f' class="{cls}"' if cls else ""
    return f'<use href="#s-{name}" x="{_fmt(x)}" y="{_fmt(y)}" width="{size}" height="{size}"{c}/>'


GLYPH_MARKS = "✓✗"


def lint(html):
    """The problems of one page, as a list of strings. An empty list: the page is right."""
    from html.parser import HTMLParser
    problems = []
    m = re.search(r"<!-- signs -->(.*?)<!-- /signs -->", html, re.S)
    if not m:
        problems.append("the page has no sheet of signs (<!-- signs --> ... <!-- /signs --> after <body>)")
    elif m.group(1).strip() != sheet():
        problems.append("the sheet of signs is not the current one (run the build)")
    for tag in re.findall(r'<(?:span|i)\b[^>]*\bclass="lens"[^>]*>', html):
        problems.append(f"an old lens element: {tag}")

    RAW = {"pre", "code", "samp", "kbd", "script", "style"}
    void = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"}

    class Walk(HTMLParser):
        def __init__(self):
            super().__init__(convert_charrefs=True)
            self.stack, self.skip = [], 0

        def handle_starttag(self, tag, attrs):
            a = dict(attrs)
            classes = (a.get("class") or "").split()
            if tag == "use" and self.stack and self.stack[-1][0] == "svg" and "sign" in self.stack[-1][1]:
                ref = (a.get("href") or a.get("xlink:href") or "").lstrip("#")
                name = ref[2:] if ref.startswith("s-") else None
                if name not in SIGNS:
                    problems.append(f'a sign names no symbol: href="#{ref}"')
                elif name.startswith("lens-"):
                    owner = next((c for t, c in reversed(self.stack[:-1]) if "state" in c), None)
                    if owner is not None:
                        want = next((STATE_FORM[c] for c in owner if c in STATE_FORM), "lens-full")
                        if want != name:
                            problems.append(f'.state.{".".join(c for c in owner if c != "state")} '
                                            f"draws #s-{name}; its form is #s-{want}")
            if tag not in void and not self.get_starttag_text().endswith("/>"):
                self.stack.append((tag, classes))

        def handle_endtag(self, tag):
            for i in range(len(self.stack) - 1, -1, -1):
                if self.stack[i][0] == tag:
                    del self.stack[i:]
                    break

        def handle_data(self, data):
            # A character shown as a character is not a mark: code, a terminal sample, or an element of class "glyph"
            # (a font specimen, a swatch of terminal colours). There the signs font draws it.
            if any(t in RAW or "glyph" in c for t, c in self.stack):
                return
            for ch in sorted(set(data) & set(GLYPH_MARKS)):
                where = " > ".join(t + "".join("." + c for c in cl) for t, cl in self.stack[-2:])
                problems.append(f"a glyph mark {ch} in text ({where}): use the sign mark-ok or mark-err")

    Walk().feed(html)
    return problems


# ---------------------------------------------------------------- run
def main(argv):
    global SIGNS, SIGNS_BUILT
    check = "--check" in argv
    svg = build_svg()
    SIGNS_BUILT = dict(re.findall(r'<symbol id="s-([\w-]+)" viewBox="0 0 12 12"><path d="([^"]+)"/></symbol>', svg))
    outputs = {
        SHEET: svg.encode(),
        FONTS / "BigBrotrSigns.woff2": build_font(TEXT_METRICS, "BigBrotr Signs", "Regular", FONTS / "AtkinsonHyperlegibleNext.woff2", True),
        FONTS / "BigBrotrSignsMono.woff2": build_font(MONO_METRICS, "BigBrotr Signs Mono", "Regular", FONTS / "IosevkaFixed-Regular.woff2", False),
    }
    stale = []
    for path, data in outputs.items():
        rel = path.relative_to(STUDY.parent)
        if path.exists() and path.read_bytes() == data:
            continue
        if check:
            stale.append(f"{rel} is stale: run study/tools/signs.py")
        else:
            path.write_bytes(data)
            print("wrote", rel)
    if stale:
        print("FAIL\n  " + "\n  ".join(stale))
        return 1
    print(f"signs: {len(SIGNS_BUILT)} signs, {sum(len(d) for d in SIGNS_BUILT.values()):,} bytes of path data")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
