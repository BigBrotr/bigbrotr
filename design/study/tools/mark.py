"""Generate every file of the BigBrotr mark from the numbers at the top of this file.

Run from the design/ folder:

    uv run --with fonttools --with skia-pathops --with uharfbuzz study/tools/mark.py
    uv run --with fonttools --with skia-pathops --with uharfbuzz study/tools/mark.py --check

--check writes nothing and exits 1 if a file in study/system/mark/ is missing or stale.
Both runs fail when a path of a written SVG leaves its view box, or a label of a lockup figure
crosses one of its lines.
The PNG files (pixel views, share.png) come from study/tools/mark_px.py.

The drawing is the owner's original: an ostrich with a surveillance camera on its head. It is
redrawn on a grid of 96 units (the tile is 96 x 96). Parts:

- the camera is built in its own frame: origin at L, in the lens, the axis u along the
  camera (slope 1 in 4, 14.04 degrees down to the right), v at a right angle (down);
- one gap G separates the parts (hood, body, mount, head);
- the front of the camera follows the owner's drawing: the camera is seen from the side and
  from below. The hood ends in one arc and shows its open mouth; the lens is four ovals
  (cap, hole, ring, glass) that lean 6 degrees more than the camera, the ring open at the top left;
- the ostrich is one closed path of nine Bezier nodes, with the eye as a hole.

Every colour comes from COLOURS, which mirrors the brand tokens in system/tokens.css.
"""
import io
import math
import sys
from pathlib import Path

import pathops
import uharfbuzz as hb
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont
from fontTools.varLib import instancer

STUDY = Path(__file__).resolve().parents[1]
OUT = STUDY / "system" / "mark"
FONT = STUDY / "system" / "fonts" / "src" / "AtkinsonHyperlegibleNext-wght.ttf"

COLOURS = {                 # mirrors --bb-violet, --bb-white, --bb-night in tokens.css
    "violet": "#5B2391",
    "white": "#F7F5FB",
    "night": "#0F0D15",
}

# ---------------------------------------------------------------- the mark, 96 x 96 units
GRID = 96
TILE_RADIUS = 2.4           # 2.5 % of the side, as on the original tile
G = 1.5                     # the one gap: between parts and between the rings of the lens

SLOPE = (4, 1)              # the camera axis: 4 across, 1 down (14.04 degrees)
L = (60.5, 27.5)            # in the lens: the origin of the camera frame
HOOD = dict(back=-35.25, top=-9.75, r_back=1.0)                                       # bottom edge: v = -G/2
BODY = dict(back=-32.25, r_top=0.5, r_bottom=4.5)                                     # top edge: v = +G/2, bottom: v = HOUSING
HOUSING = 7.0               # the bottom of the body and of the lens cap
# The front of the camera follows the owner's drawing: the camera is seen from the side and from
# below, so the hood shows its open mouth and the lens is a stack of ovals. All in the camera frame.
NOSE = dict(centre=(1.0, -8.75), r=9.25, r_top=1.75)        # the front of the hood: one arc; rounded where it meets the top
MOUTH = dict(diag=-3.25, strip=1.0, inner=(0.25, -8.25), r_inner=8.75, r_bend=4.5, r_corner=0.75, tip=-1.75, r_joint=4.0)
#   the mouth is the open underside of the hood: under the line u + v = diag (45 degrees), under
#   the top strip, inside the inner arc. The claw between the two arcs ends at v = tip.
LEAN = 6.0                  # degrees: the ovals lean this much more than the camera (top towards the front)
#   the ovals of the lens, out to in: centre u, v, half width, half height
CAP = (-0.25, -0.5, 6.0, 9.25)      # the end of the body: white
HOLE = (0.25, 0.5, 3.75, 5.75)      # violet
RING = (0.25, 0.5, 2.5, 4.25)       # white, open at the top left, with round ends
GLASS = (0.0, 0.5, 1.75, 2.75)      # violet
RING_OPEN = (170, 300)              # degrees from the axis u towards v, seen from the centre of the glass: the ring is open between them
CAP_JOINT = 3.5             # the radius of the corner where the bottom of the body meets the cap
CAP_GAP = 1.25              # the cap ends this far (in u + v) under the diagonal of the mouth
FRONT = NOSE["centre"][0] + NOSE["r"]          # the foremost point of the hood, on the nose arc
MOUNT = dict(left=37.25, right=44.25, bottom=33.0, r_left=0.75, r_right=1.75, stem_left=38.5, stem_right=41.75,
             head_gap=G / 2)   # the stem stands half a gap above the head, as on the drawing: 2 units of stem, 1 px at 48 px

# The ostrich: (x, y, handle in, handle out); handles are offsets from the node. Clockwise from
# the front of the neck at the bottom edge. None: a straight line.
BIRD = [
    (42.25, 96.0, None, (-3.0, -24.0)),        # neck, front, at the bottom edge: the base flares to the right as on the drawing
    (53.75, 51.6, (-15.0, 0), (3.25, 0)),      # throat; the line under the beak starts here, level
    (65.0, 51.5, (-1.0, 0), (2.5, 0)),         # under the beak, before the tip
    (70.75, 48.25, (0, 2.75), (0, -2.75)),     # tip of the beak
    (55.25, 44.5, (4.0, 2.5), (-4.8, -3.0)),   # where the beak meets the forehead
    (40.0, 35.75, (14.0, 0), (-9.5, 0)),       # top of the head
    (26.0, 46.75, (0, -5.5), (0, 6.75)),       # back of the head
    (30.0, 73.75, (0, -10.25), (0, 11.75)),    # back of the neck, narrowest
    (26.25, 96.0, (3.0, -7.25), None),         # neck, back, at the bottom edge
]
EYE = (45.5, 44.25, 3.25)   # centre and radius; a hole

# ---------------------------------------------------------------- the small cuts
# The head and the camera only, cropped from the mark and enlarged, drawn for the pixel grid:
# a heavier gap (1 px), a lens of one oval (cap and hole), a heavier claw, the eye on the pixel grid.
#   crop: x, y of the top left corner and the side of the square, in mark units
#   move: the camera and the mount move by (dx, dy) mark units, to even out the space at the sides
#   ring: the inner ring of the lens is drawn; split: the gap between hood and body
#   set: numbers of the camera front that this cut replaces (heavier lines for the pixel grid)
# Both cuts show the whole camera and the head, with the same space at the left, at the right and
# above the camera; the neck runs out of the bottom edge. The eye sits on the pixel grid.
SMALL = dict(grid=32, radius=0.8, crop=(22.75, 6.85, 52.0), gap=1.625, ring=False,
             split=True, eye=3.25, move=(-0.5, 0.0), mount=True,
             set=dict(MOUTH=dict(MOUTH, strip=1.625, r_inner=8.25),                  # 13/8 mark units = 1 px
                      MOUNT=dict(MOUNT, stem_left=MOUNT["left"], stem_right=MOUNT["right"])))   # the mount is one block
SMALL16 = dict(grid=16, radius=0.4, crop=(22.75, 5.25, 52.0), gap=3.25, ring=False,
               split=False, eye=3.5, move=(-0.8, -1.0), mount=False,
               set=dict(MOUTH=dict(MOUTH, strip=2.5, r_inner=7.0, tip=-2.5)))        # 13/4 mark units = 1 px; the claw ends on the cap

# ---------------------------------------------------------------- wordmark and lockups
NAME = "BigBrotr"
WORD_WEIGHT = 700
WORD_TRACKING = -0.02       # em, added after each letter but the last
# Lockups, in units of the mark height M: the cap height of the wordmark, the gap between mark
# and wordmark (horizontal: mark edge to the stem of the B; stacked: mark bottom to the cap top),
# and the clear space around the whole lockup.
LOCKUP = dict(cap=0.40, gap=0.28, stacked_cap=0.32, stacked_gap=0.24, clear=0.25)
SHARE = dict(w=1200, h=630, mark=208, text="--text-h1")   # px; the line under the name is a type token; everything sits in the centre square (630 x 630)
TAGLINE = "Nostr observatory and archive"

K = 0.5522847498            # circle as four cubic curves


# ---------------------------------------------------------------- geometry
def circle(cx, cy, r):
    p, k = pathops.Path(), K * r
    p.moveTo(cx + r, cy)
    p.cubicTo(cx + r, cy + k, cx + k, cy + r, cx, cy + r)
    p.cubicTo(cx - k, cy + r, cx - r, cy + k, cx - r, cy)
    p.cubicTo(cx - r, cy - k, cx - k, cy - r, cx, cy - r)
    p.cubicTo(cx + k, cy - r, cx + r, cy - k, cx + r, cy)
    p.close()
    return p


def rect(x0, y0, x1, y1, r=(0, 0, 0, 0)):
    """A rectangle; r = corner radii (top left, top right, bottom right, bottom left)."""
    tl, tr, br, bl = r
    p = pathops.Path()
    p.moveTo(x0 + tl, y0)
    p.lineTo(x1 - tr, y0)
    if tr:
        p.cubicTo(x1 - tr + K * tr, y0, x1, y0 + tr - K * tr, x1, y0 + tr)
    p.lineTo(x1, y1 - br)
    if br:
        p.cubicTo(x1, y1 - br + K * br, x1 - br + K * br, y1, x1 - br, y1)
    p.lineTo(x0 + bl, y1)
    if bl:
        p.cubicTo(x0 + bl - K * bl, y1, x0, y1 - bl + K * bl, x0, y1 - bl)
    p.lineTo(x0, y0 + tl)
    if tl:
        p.cubicTo(x0, y0 + tl - K * tl, x0 + tl - K * tl, y0, x0 + tl, y0)
    p.close()
    return p


def union(*ps):
    out = ps[0]
    for p in ps[1:]:
        out = pathops.op(out, p, pathops.PathOp.UNION)
    return out


def minus(a, b):
    return pathops.op(a, b, pathops.PathOp.DIFFERENCE)


def both(a, b):
    return pathops.op(a, b, pathops.PathOp.INTERSECTION)


def ring(r0, r1):
    return minus(circle(0, 0, r1), circle(0, 0, r0))


def axis():
    n = math.hypot(*SLOPE)
    return SLOPE[0] / n, SLOPE[1] / n


def to_tile(p, origin=L):
    """Camera frame to tile: turn by the axis angle, then move the origin to L."""
    c, s = axis()
    return p.transform(c, s, -s, c, origin[0], origin[1])


def frame_point(u, v, origin=L):
    c, s = axis()
    return origin[0] + u * c - v * s, origin[1] + u * s + v * c


def camera(gap=G, split=True, ring=True, mouth=True):
    return to_tile(camera_frame(gap, split, ring, mouth))


def ellipse(cu, cv, a, b, lean=None):
    """An oval in the camera frame: half width a, half height b, leaning by LEAN (top towards +u)."""
    t = math.radians(LEAN if lean is None else lean)
    return circle(0, 0, 1).transform(a * math.cos(t), a * math.sin(t), -b * math.sin(t), b * math.cos(t), cu, cv)


def poly(*pts):
    p = pathops.Path()
    p.moveTo(*pts[0])
    for q in pts[1:]:
        p.lineTo(*q)
    p.close()
    return p


def sliver(t1, corner, t2, centre, r):
    """The part of a corner that a fillet of radius r takes away: between the two tangent points."""
    return minus(poly(t1, corner, t2, centre), circle(centre[0], centre[1], r))


BIG = 60


def hood_frame(gap=G, split=True, mouth=True):
    """The hood: the bar, its front cut by the nose arc, and the open mouth taken out of it."""
    h = gap / 2 if split else 0
    (nu, nv), nr, rt = NOSE["centre"], NOSE["r"], NOSE["r_top"]
    top = HOOD["top"]
    bar = rect(HOOD["back"], top, nu, -h, (HOOD["r_back"], 0, 0, HOOD["r_back"]))
    shape = union(bar, both(rect(nu - 1, top, nu + nr, -h), circle(nu, nv, nr)))
    # the corner of the top edge and the nose arc, rounded
    fu = nu + math.sqrt((nr - rt) ** 2 - (top + rt - nv) ** 2)
    k = nr / (nr - rt)
    on_arc = (nu + (fu - nu) * k, nv + (top + rt - nv) * k)
    corner = (nu + math.sqrt(nr ** 2 - (top - nv) ** 2), top)
    shape = minus(shape, sliver((fu, top), (corner[0] + 1, top - 1), on_arc, (fu, top + rt), rt))
    if not mouth:
        return shape
    shape = minus(shape, mouth_frame())
    if split:
        # the corner of the bottom edge and the diagonal of the mouth, rounded
        d, rj, w = MOUTH["diag"], MOUTH["r_joint"], math.sqrt(0.5)
        c = (d + h + rj - rj / w, -h - rj)
        shape = minus(shape, sliver((c[0], -h), (d + h, -h), (c[0] + rj * w, c[1] + rj * w), c, rj))
    return shape


def under_diagonal(d):
    """The half plane u + v >= d: the side of the lens."""
    return poly((d - BIG, BIG), (d + BIG, -BIG), (BIG, -BIG), (BIG, BIG))


def mouth_frame():
    """What the open underside takes from the hood: the mouth, and everything under the tip of the claw."""
    d, st = MOUTH["diag"], HOOD["top"] + MOUTH["strip"]
    (iu, iv), ir, rb, rc = MOUTH["inner"], MOUTH["r_inner"], MOUTH["r_bend"], MOUTH["r_corner"]
    m = both(under_diagonal(d), rect(-BIG, st, BIG, BIG))
    m = both(m, union(circle(iu, iv, ir), rect(-BIG, MOUTH["tip"], BIG, BIG)))
    # the bend: where the diagonal meets the strip, rounded (the mouth loses the sliver)
    w = math.sqrt(0.5)
    c_bend = (d - st + rb * math.tan(math.radians(22.5)), st + rb)
    m = minus(m, sliver((c_bend[0], st), (d - st, st), (c_bend[0] - rb * w, c_bend[1] - rb * w), c_bend, rb))
    # the corner of the strip and the inner arc, rounded
    cu = iu + math.sqrt((ir - rc) ** 2 - (st + rc - iv) ** 2)
    k = ir / (ir - rc)
    on_arc = (iu + (cu - iu) * k, iv + (st + rc - iv) * k)
    return minus(m, sliver((cu, st), (cu + 2 * rc, st - rc), on_arc, (cu, st + rc), rc))


def _in_oval(spec, p):
    """Where the point p is in an oval: under 1 inside, 1 on the edge."""
    cu, cv, a, b = spec
    t = math.radians(LEAN)
    x, y = p[0] - cu, p[1] - cv
    return math.hypot((x * math.cos(t) + y * math.sin(t)) / a, (-x * math.sin(t) + y * math.cos(t)) / b)


def _solve(f, lo, hi):
    """The zero of a rising function between lo and hi."""
    for _ in range(60):
        mid = (lo + hi) / 2
        lo, hi = (mid, hi) if f(mid) < 0 else (lo, mid)
    return (lo + hi) / 2


def cap_joint():
    """What the round corner takes from the cap, where the bottom of the body meets the oval."""
    r = CAP_JOINT
    turn = [(math.cos(math.radians(i / 4)), math.sin(math.radians(i / 4))) for i in range(-360, 361)]   # the lower right of the circle

    def far(u):          # the point of the circle that is nearest to the edge of the oval, or past it
        return max(((u + r * x, HOUSING - r + r * y) for x, y in turn), key=lambda q: _in_oval(CAP, q))

    u = _solve(lambda u: _in_oval(CAP, far(u)) - 1, CAP[0], CAP[0] + CAP[2] + CAP[3])
    t, c = far(u), (u, HOUSING - r)
    n = ((t[0] - c[0]) / r, (t[1] - c[1]) / r)
    corner = (t[0] - n[1] * (HOUSING - t[1]) / n[0], HOUSING)      # where the tangent at t meets the bottom line
    return sliver((u, HOUSING), corner, t, c, r)


def _oval_point(spec, th):
    cu, cv, a, b = spec
    t = math.radians(LEAN)
    x, y = a * math.cos(th), b * math.sin(th)
    return (cu + x * math.cos(t) - y * math.sin(t), cv + x * math.sin(t) + y * math.cos(t))


def _oval_arc(pen, spec, th0, th1):
    """Draw the arc of an oval from th0 to th1 (radians, in the oval's own turn), as curves of 90 degrees at most."""
    cu, cv, a, b = spec
    t = math.radians(LEAN)
    n = math.ceil(abs(th1 - th0) / (math.pi / 2) - 1e-9)
    step = (th1 - th0) / n
    k = 4 / 3 * math.tan(step / 4)

    def turn(x, y):
        return (x * math.cos(t) - y * math.sin(t), x * math.sin(t) + y * math.cos(t))

    for i in range(n):
        a0, a1 = th0 + i * step, th0 + (i + 1) * step
        p0, p1 = _oval_point(spec, a0), _oval_point(spec, a1)
        d0, d1 = turn(-a * math.sin(a0) * k, b * math.cos(a0) * k), turn(-a * math.sin(a1) * k, b * math.cos(a1) * k)
        pen.cubicTo(p0[0] + d0[0], p0[1] + d0[1], p1[0] - d1[0], p1[1] - d1[1], *p1)


def ring_frame():
    """The ring of the lens: the space between two ovals, open at the top left, with round ends. One path of eight curves."""
    c = GLASS[:2]
    t = math.radians(LEAN)
    ends = []
    for deg in RING_OPEN:
        x, y = math.cos(math.radians(deg)), math.sin(math.radians(deg))
        row = []
        for o in (RING, GLASS):
            s = _solve(lambda s: _in_oval(o, (c[0] + s * x, c[1] + s * y)) - 1, 0, BIG)
            px, py = c[0] + s * x - o[0], c[1] + s * y - o[1]
            row.append(math.atan2((-px * math.sin(t) + py * math.cos(t)) / o[3], (px * math.cos(t) + py * math.sin(t)) / o[2]))
        ends.append((row, (-y, x)))             # the turn of each oval at this end, and the way into the opening
    (out0, in0), way0 = ends[0]                 # the lower end
    (out1, in1), way1 = ends[1]                 # the upper end
    out0 += 2 * math.pi * (out0 < out1)
    in0 += 2 * math.pi * (in0 < in1)
    p = pathops.Path()
    p.moveTo(*_oval_point(RING, out1))
    _oval_arc(p, RING, out1, out0)
    a, b = _oval_point(RING, out0), _oval_point(GLASS, in0)
    h = 2 / 3 * math.hypot(a[0] - b[0], a[1] - b[1])
    p.cubicTo(a[0] + h * way0[0], a[1] + h * way0[1], b[0] + h * way0[0], b[1] + h * way0[1], *b)
    _oval_arc(p, GLASS, in0, in1)
    a, b = _oval_point(GLASS, in1), _oval_point(RING, out1)
    h = 2 / 3 * math.hypot(a[0] - b[0], a[1] - b[1])
    p.cubicTo(a[0] - h * way1[0], a[1] - h * way1[1], b[0] - h * way1[0], b[1] - h * way1[1], *b)
    p.close()
    return p


def lens_frame(gap=G, split=True, ring=True, mouth=True):
    """The body and the ovals of the lens: cap, hole, ring, glass."""
    h = gap / 2 if split else 0
    body = rect(BODY["back"], h, CAP[0], HOUSING, (BODY["r_top"], 0, 0, BODY["r_bottom"]))
    d = MOUTH["diag"] + CAP_GAP
    seen = union(rect(-BIG, h, BIG, BIG), under_diagonal(d)) if mouth else rect(-BIG, h, BIG, BIG)
    cap = both(both(ellipse(*CAP), rect(-BIG, -BIG, BIG, HOUSING)), seen)
    shape = minus(minus(union(body, cap), cap_joint()), ellipse(*HOLE))
    return union(shape, ring_frame()) if ring else shape


def camera_frame(gap=G, split=True, ring=True, mouth=True):
    """The camera in its own frame: origin at L, u along the axis, v across (down)."""
    return union(hood_frame(gap, split, mouth), lens_frame(gap, split, ring, mouth))


def mount(gap=G, head_gap=None):
    """The plate a gap below the body and the stem down to the head. A small cut keeps its own gap above the head."""
    below = to_tile(rect(-40, HOUSING + gap, 40, 40))          # everything a gap below the body
    plate = both(rect(MOUNT["left"], 20, MOUNT["right"], MOUNT["bottom"], (0, 0, MOUNT["r_right"], MOUNT["r_left"])), below)
    stem = rect(MOUNT["stem_left"], MOUNT["bottom"] - 1, MOUNT["stem_right"], BIRD[5][1] - (MOUNT["head_gap"] if head_gap is None else head_gap))
    return union(plate, stem)


def bird(eye=EYE[2]):
    p = pathops.Path()
    n = len(BIRD)
    p.moveTo(BIRD[0][0], BIRD[0][1])
    for i in range(n):
        a, b = BIRD[i], BIRD[(i + 1) % n]
        if a[3] is None and b[2] is None:
            p.lineTo(b[0], b[1])
        else:
            ho, hi = a[3] or (0, 0), b[2] or (0, 0)
            p.cubicTo(a[0] + ho[0], a[1] + ho[1], b[0] + hi[0], b[1] + hi[1], b[0], b[1])
    p.close()
    return minus(p, circle(EYE[0], EYE[1], eye))


def drawing():
    """The whole drawing, one path, clipped to the tile."""
    return both(union(camera(), mount(), bird()), rect(0, 0, GRID, GRID))


def small(spec):
    """A small cut: the parts drawn with the spec's gap, lens and eye, then cropped and enlarged."""
    x0, y0, side = spec["crop"]
    k = spec["grid"] / side
    keep = {name: globals()[name] for name in spec["set"]}
    globals().update(spec["set"])
    try:
        top = union(camera(spec["gap"], spec["split"], spec["ring"], spec.get("mouth", True)), *([mount(spec["gap"], spec["gap"])] if spec["mount"] else []))
    finally:
        globals().update(keep)
    parts = union(top.transform(1, 0, 0, 1, *spec["move"]), bird(spec["eye"]))
    return both(parts.transform(k, 0, 0, k, -x0 * k, -y0 * k), rect(0, 0, spec["grid"], spec["grid"]))


# ---------------------------------------------------------------- wordmark
_FONT = {}


def font(weight=WORD_WEIGHT):
    if weight not in _FONT:
        f = instancer.instantiateVariableFont(TTFont(FONT), {"wght": weight}, inplace=False)
        buf = io.BytesIO()
        f.save(buf)
        _FONT[weight] = (f, buf.getvalue())
    return _FONT[weight]


def text_path(text, size, weight=WORD_WEIGHT, tracking=WORD_TRACKING):
    """Text outlined to one path: baseline at y = 0, left edge of the first advance at x = 0.
    Shaped with HarfBuzz (kerning on), outlines from fontTools, overlaps removed."""
    f, data = font(weight)
    hbf = hb.Font(hb.Face(data))
    buf = hb.Buffer()
    buf.add_str(text)
    buf.guess_segment_properties()
    hb.shape(hbf, buf, {"kern": True, "liga": False})
    upm = f["head"].unitsPerEm
    k = size / upm
    glyphs, order = f.getGlyphSet(), f.getGlyphOrder()
    out, x = pathops.Path(), 0.0
    infos, poss = buf.glyph_infos, buf.glyph_positions
    for i, (info, pos) in enumerate(zip(infos, poss)):
        pen = TransformPen(out.getPen(glyphSet=glyphs), (k, 0, 0, -k, x + pos.x_offset * k, -pos.y_offset * k))
        glyphs[order[info.codepoint]].draw(pen)
        x += pos.x_advance * k + (tracking * size if i < len(infos) - 1 else 0)
    out.simplify()
    return out, x


def cap_height(size, weight=WORD_WEIGHT):
    f, _ = font(weight)
    return f["OS/2"].sCapHeight / f["head"].unitsPerEm * size


# ---------------------------------------------------------------- output
def num(v):
    s = f"{v:.2f}".rstrip("0").rstrip(".")
    return "0" if s in ("-0", "") else s


class _NoStubs:
    """A pen that drops the lines of no length that the path operations can leave behind."""

    def __init__(self, pen):
        self.pen, self.at = pen, None

    def _key(self, pt):
        return num(pt[0]), num(pt[1])

    def moveTo(self, pt):
        self.at = self._key(pt)
        self.pen.moveTo(pt)

    def lineTo(self, pt):
        if self._key(pt) != self.at:
            self.at = self._key(pt)
            self.pen.lineTo(pt)

    def curveTo(self, *pts):
        self.at = self._key(pts[-1])
        self.pen.curveTo(*pts)

    def qCurveTo(self, *pts):
        self.at = self._key(pts[-1])
        self.pen.qCurveTo(*pts)

    def closePath(self):
        self.pen.closePath()

    def endPath(self):
        self.pen.endPath()


def d_of(path):
    pen = SVGPathPen(None, ntos=num)
    path.draw(_NoStubs(pen))
    return pen.getCommands()


def nodes_of(path):
    return sum(1 for _ in path.segments)


def svg(view, inner, label="BigBrotr", extra=""):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{view}" role="img" aria-label="{label}"{extra}>'
            f'<title>{label}</title>{inner}</svg>\n')


def tile(ground, side=GRID, radius=TILE_RADIUS):
    return f'<rect width="{num(side)}" height="{num(side)}" rx="{num(radius)}" fill="{ground}"/>'


def mark_svg(ground, fg):
    return svg(f"0 0 {GRID} {GRID}", tile(COLOURS[ground]) + f'<path fill="{COLOURS[fg]}" d="{d_of(drawing())}"/>')


def glyph_view():
    x0, y0, x1, y1 = drawing().bounds
    x0, y0, x1 = math.floor(x0), math.floor(y0), math.ceil(x1)
    return f"{x0} {y0} {x1 - x0} {GRID - y0}"


def wordmark(cap):
    """The wordmark with the given cap height: its path (left edge of the B at x = 0, cap top at
    y = 0) and its width."""
    size = cap / cap_height(1)
    p, _ = text_path(NAME, size)
    x0, _, x1, _ = p.bounds
    return p.transform(1, 0, 0, 1, -x0, cap), x1 - x0


def lockup(ink, stacked=False):
    m = GRID
    word, w = wordmark(LOCKUP["stacked_cap" if stacked else "cap"] * m)
    tilepath = f'<rect width="{m}" height="{m}" rx="{num(TILE_RADIUS)}" fill="{COLOURS["violet"]}"/>'
    art = drawing()
    if stacked:
        width = max(w, m)
        art = art.transform(1, 0, 0, 1, (width - m) / 2, 0)
        tilepath = tilepath.replace("<rect ", f'<rect x="{num((width - m) / 2)}" ')
        word = word.transform(1, 0, 0, 1, (width - w) / 2, m + LOCKUP["stacked_gap"] * m)
        _, _, _, y1 = word.bounds
        view = f"0 0 {num(width)} {num(math.ceil(y1))}"
    else:
        cap = LOCKUP["cap"] * m
        word = word.transform(1, 0, 0, 1, m + LOCKUP["gap"] * m, (m - cap) / 2)
        view = f"0 0 {num(math.ceil(m + LOCKUP['gap'] * m + w))} {m}"
    return svg(view, tilepath + f'<path fill="{COLOURS["white"]}" d="{d_of(art)}"/>'
               + f'<path fill="{COLOURS[ink]}" d="{d_of(word)}"/>')


def word_view(word, w):
    """The view of a wordmark from the real bounds of its outline: the dot of the i stands above the cap top
    (y = 0), the g goes under the baseline."""
    _, y0, _, y1 = word.bounds
    top = min(0, math.floor(y0))
    return top, f"0 {num(top)} {num(math.ceil(w))} {num(math.ceil(y1) - top)}"


def wordmark_svg():
    word, w = wordmark(100)
    return svg(word_view(word, w)[1], f'<path fill="currentColor" d="{d_of(word)}"/>')


# ---------------------------------------------------------------- construction figure
CONSTRUCTION_STYLE = (   # scoped to svg.mk, so that it can be inlined in a page
    "<style>"
    ".mk .ln{fill:none;stroke:currentColor;stroke-width:1;vector-effect:non-scaling-stroke}"
    ".mk .g1{opacity:.10}.mk .g2{opacity:.22}.mk .dash{stroke-dasharray:4 3}"
    ".mk .key{stroke:var(--accent,currentColor)}"
    ".mk .fill{fill:currentColor;opacity:.13}"
    ".mk .node{fill:var(--surface,Canvas);stroke:currentColor;stroke-width:1;vector-effect:non-scaling-stroke}"
    ".mk .dot{fill:currentColor}"
    ".mk text{font-family:var(--font-mono,monospace);fill:currentColor}"
    ".mk.construction text{font-size:2.4px}.mk.construction-camera text{font-size:1.25px}.mk.lockup-spec text{font-size:11px}"
    ".mk .tk{fill:var(--accent,currentColor)}.mk .tm{opacity:.62}.mk .end{text-anchor:end}.mk .mid{text-anchor:middle}"
    ".mk .lt{fill:var(--accent,currentColor)}"
    "</style>"
)


def _line(x0, y0, x1, y1, cls="ln"):
    return f'<path class="{cls}" d="M{num(x0)} {num(y0)}L{num(x1)} {num(y1)}"/>'


def _text(x, y, s, cls=""):
    c = f' class="{cls}"' if cls else ""
    return f'<text{c} x="{num(x)}" y="{num(y)}">{s}</text>'


def construction():
    out = [CONSTRUCTION_STYLE]
    # grid: a line every 4 units, a heavier line every 16; numbers every 16
    for i in range(0, GRID + 1, 4):
        cls = "ln g2" if i % 16 == 0 else "ln g1"
        out.append(_line(i, 0, i, GRID, cls) + _line(0, i, GRID, i, cls))
    for i in range(0, GRID + 1, 16):
        out.append(_text(i, -2, str(i), "tm mid") + _text(-1.6, i + 0.8, str(i), "tm end"))
    out.append(f'<rect class="ln" width="{GRID}" height="{GRID}" rx="{num(TILE_RADIUS)}"/>')
    out.append(f'<path class="fill" d="{d_of(drawing())}"/>')
    # the camera frame: the axis through L, and the construction boxes of hood and body
    a0, a1 = frame_point(HOOD["back"] - 4, 0), frame_point(FRONT + 8, 0)
    out.append(_line(*a0, *a1, "ln key dash"))
    v0, v1 = frame_point(0, HOOD["top"] - 3), frame_point(0, HOUSING + 3)
    out.append(_line(*v0, *v1, "ln key dash"))
    h = G / 2
    for box in ((HOOD["back"], HOOD["top"], FRONT, -h), (BODY["back"], h, CAP[0], HOUSING)):
        out.append(f'<path class="ln key" d="{d_of(to_tile(rect(*box)))}"/>')
    for oval in (CAP, HOLE, RING, GLASS):
        out.append(f'<path class="ln key" d="{d_of(to_tile(ellipse(*oval)))}"/>')
    # the ostrich: nodes and handles
    for x, y, hi, ho in BIRD:
        for hnd in (hi, ho):
            if hnd:
                out.append(_line(x, y, x + hnd[0], y + hnd[1], "ln g2"))
                out.append(f'<circle class="dot" cx="{num(x + hnd[0])}" cy="{num(y + hnd[1])}" r=".45"/>')
        out.append(f'<rect class="node" x="{num(x - .8)}" y="{num(y - .8)}" width="1.6" height="1.6"/>')
    ex, ey, er = EYE
    lx, ly = L
    out.append(f'<circle class="ln key" cx="{num(ex)}" cy="{num(ey)}" r="{num(er)}"/>')
    out.append(_line(ex - 1, ey, ex + 1, ey, "ln key") + _line(ex, ey - 1, ex, ey + 1, "ln key"))
    tx, ty = frame_point(FRONT + 8.6, 0)
    out.append(_text(tx, ty + 0.8, "u", "tk"))
    tx, ty = frame_point(-0.6, HOUSING + 4.6)
    out.append(_text(tx, ty, "v", "tk"))
    # the key, in the empty part of the tile
    labels = [
        ("L", f"{num(L[0])}, {num(L[1])}"),
        ("axis", f"{SLOPE[1]} : {SLOPE[0]} \u00b7 14.04\u00b0"),
        ("lens", f"4 ovals \u00b7 lean {num(LEAN)}\u00b0"),
        ("gap G", f"{num(G)}, between parts"),
        ("eye", f"{num(ex)}, {num(ey)} \u00b7 r {num(er)}"),
        ("ostrich", f"{len(BIRD)} nodes"),
        ("tile", f"{GRID} \u00b7 radius {num(TILE_RADIUS)}"),
    ]
    for i, (k, v) in enumerate(labels):
        y = 62 + i * 4.6
        out.append(_text(54, y, k, "tk") + _text(64, y, v))
    return svg(f"-8 -6 {GRID + 12} {GRID + 9}", "".join(out), "Construction of the BigBrotr mark on a 96-unit grid",
               ' class="mk construction"')


def construction_camera():
    """The camera in its own frame, three times larger, with the numbers of hood, mouth, body and lens."""
    h = G / 2
    u0, u1, v0, v1 = -37, 14, -11, 9          # the grid
    out = [CONSTRUCTION_STYLE]
    for u in range(u0, u1 + 1):
        out.append(_line(u, v0, u, v1, "ln g2" if u % 4 == 0 else "ln g1"))
        if u % 4 == 0:
            out.append(_text(u, v1 + 1.6, str(u), "tm mid"))
    for v in range(v0, v1 + 1):
        out.append(_line(u0, v, u1, v, "ln g2" if v % 4 == 0 else "ln g1"))
        if v % 4 == 0 and v:
            out.append(_text(u0 - 0.6, v + 0.4, str(v), "tm end"))
    out.append(f'<path class="fill" d="{d_of(camera_frame())}"/>')
    out.append(_line(HOOD["back"], 0, u1 + 1, 0, "ln key dash") + _line(0, v0, 0, v1 + 0.5, "ln key dash"))
    for box in ((HOOD["back"], HOOD["top"], FRONT, -h), (BODY["back"], h, CAP[0], HOUSING)):
        out.append(f'<path class="ln key" d="{d_of(rect(*box))}"/>')
    for oval in (CAP, HOLE, RING, GLASS):
        out.append(f'<path class="ln key" d="{d_of(ellipse(*oval))}"/>')
    (nu, nv), nr = NOSE["centre"], NOSE["r"]
    (iu, iv), ir = MOUTH["inner"], MOUTH["r_inner"]
    st, d = HOOD["top"] + MOUTH["strip"], MOUTH["diag"]
    out.append(f'<path class="ln key dash" d="{d_of(both(circle(nu, nv, nr), rect(nu + 2, v0, u1, v1)))}"/>')
    out.append(f'<path class="ln key dash" d="{d_of(both(circle(iu, iv, ir), rect(iu + 2, v0, u1, v1)))}"/>')
    out.append(_line(d + 0.5, -0.5, d - st + 0.5, st - 0.5, "ln key dash"))      # the diagonal of the mouth
    for cu, cv in ((nu, nv), (iu, iv)):
        out.append(f'<circle class="dot" cx="{num(cu)}" cy="{num(cv)}" r=".18"/>')

    def note(x, y, tx, ty, text):
        out.append(_line(x, y, tx, ty, "ln g2") + _text(tx + 0.4, ty + 0.4, text, "tk"))
    # the gap between hood and body: a label in the column of the v numbers, clear of the axis
    out.append(_text(u0 - 0.6, 0.42, f"G {num(G)}", "tk end"))
    note(nu + nr, nv, u1 + 1, -9.4, f"nose arc \u00b7 r {num(nr)} from {num(nu)}, {num(nv)}")
    note(iu + ir - 0.4, -6, u1 + 1, -7.0, f"inner arc \u00b7 r {num(ir)} from {num(iu)}, {num(iv)}")
    note(d + 6.5, -6.5, u1 + 1, -4.6, f"mouth \u00b7 u + v \u2265 {num(d)} \u00b7 strip {num(MOUTH['strip'])}")
    note(CAP[0] + CAP[2] - 0.3, 1.0, u1 + 1, 1.4, f"cap {num(CAP[2])} \u00d7 {num(CAP[3])} \u00b7 hole {num(HOLE[2])} \u00d7 {num(HOLE[3])}")
    note(RING[0] + RING[2] - 0.3, 2.6, u1 + 1, 3.8, f"ring {num(RING[2])} \u00d7 {num(RING[3])} \u00b7 glass {num(GLASS[2])} \u00d7 {num(GLASS[3])}")
    note(2, HOUSING, u1 + 1, 6.2, f"ovals lean {num(LEAN)}\u00b0 \u00b7 bottom v {num(HOUSING)}")
    out.append(_text(HOOD["back"] + 0.6, HOOD["top"] + 1.6, f"hood \u00b7 u {num(HOOD['back'])} \u2026 {num(FRONT)} \u00b7 v {num(HOOD['top'])} \u2026 -{num(h)}", "tk"))
    out.append(_text(BODY["back"] + 1.4, HOUSING - 1.0, f"body \u00b7 u {num(BODY['back'])} \u2026 the hole \u00b7 v {num(h)} \u2026 {num(HOUSING)}", "tk"))
    out.append(_text(u1 + 1.3, 0.42, "u", "tk") + _text(0.4, v1 + 0.4, "v", "tk"))
    return svg(f"{u0 - 5} {v0 - 1} {u1 - u0 + 5 + 27} {v1 - v0 + 4}", "".join(out), "The camera in its own frame",
               ' class="mk construction-camera"')


def parts_table():
    """The parts of the mark with their numbers, as table rows for the identity fragment."""
    lx, ly = L
    h = num(G / 2)
    rows = [
        ("Grid, tile", f"{GRID} \u00d7 {GRID}", f"corner radius {num(TILE_RADIUS)} (2.5 %)"),
        ("Gap G", num(G), "between hood, body, mount and head"),
        ("Camera axis", f"{SLOPE[1]} : {SLOPE[0]}", "14.04\u00b0 down to the right; frame u along the axis, v across, origin L"),
        ("Origin L", f"{num(lx)}, {num(ly)}", "origin of the camera frame; the ovals of the lens sit around it"),
        ("Hood", f"u {num(HOOD['back'])} \u2026 {num(FRONT)}, v {num(HOOD['top'])} \u2026 -{h}",
         f"back corners {num(HOOD['r_back'])}; the front is one arc, r {num(NOSE['r'])} from {num(NOSE['centre'][0])}, {num(NOSE['centre'][1])}"),
        ("Mouth", f"u + v \u2265 {num(MOUTH['diag'])}", f"the open underside of the hood: a 45\u00b0 edge, a strip of {num(MOUTH['strip'])} at the top, "
         f"and a claw between the nose arc and an inner arc, r {num(MOUTH['r_inner'])} from {num(MOUTH['inner'][0])}, {num(MOUTH['inner'][1])}"),
        ("Body", f"u {num(BODY['back'])} \u2026 the hole, v {h} \u2026 {num(HOUSING)}", f"back corners {num(BODY['r_top'])} and {num(BODY['r_bottom'])}; ends in the cap"),
        ("Lens", " \u00b7 ".join(f"{num(o[2])} \u00d7 {num(o[3])}" for o in (CAP, HOLE, RING, GLASS)),
         f"cap, hole, ring, glass: four ovals, half width \u00d7 half height, leaning {num(LEAN)}\u00b0 more than the camera; the ring is open at the top left, from {RING_OPEN[0]}\u00b0 to {RING_OPEN[1]}\u00b0, with round ends"),
        ("Mount", f"x {num(MOUNT['left'])} \u2026 {num(MOUNT['right'])}, y \u2026 {num(MOUNT['bottom'])}",
         f"stem x {num(MOUNT['stem_left'])} \u2026 {num(MOUNT['stem_right'])}; G below the body, G/2 above the head, as on the drawing"),
        ("Ostrich", f"{len(BIRD)} nodes", "one closed path; handles horizontal or vertical at the extremes"),
        ("Eye", f"{num(EYE[0])}, {num(EYE[1])} \u00b7 r {num(EYE[2])}", "a hole"),
    ]
    cells = []
    for a, b, c in rows:
        # data-label: the column name for the narrow list form (build.py writes the same)
        cells.append(f"<tr><td>{a}</td><td data-label=\"Numbers and rule\"><span class=\"d\">{b}</span><br><span class=\"why\">{c}</span></td></tr>")
    return "\n".join(cells)


LABEL = 11          # the size of a label in the lockup figures, in units (CONSTRUCTION_STYLE)


def label_box(x, y, text, anchor="start"):
    """The box of a label in mono: 0.6 em a character (wider than the shipped face, to be safe), cap height 0.75 em."""
    w = 0.6 * LABEL * len(text)
    x0 = x - w if anchor == "end" else x - w / 2 if anchor == "mid" else x
    return (x0, y - 0.75 * LABEL, x0 + w, y)


def crosses(box, line):
    """Whether a line segment passes through a box (with 1 unit of air)."""
    x0, y0, x1, y1 = box[0] - 1, box[1] - 1, box[2] + 1, box[3] + 1
    (ax, ay), (bx, by) = line
    for i in range(101):
        t = i / 100
        px, py = ax + (bx - ax) * t, ay + (by - ay) * t
        if x0 <= px <= x1 and y0 <= py <= y1:
            return True
    return False


def lockup_spec(stacked=False, problems=None):
    """A lockup with its spacing rules drawn on it, for the identity fragment (inline SVG).
    No label crosses a line of the figure; the brackets on the right stand outside the clear space."""
    m = GRID
    c = LOCKUP["stacked_cap" if stacked else "cap"] * m
    word, w = wordmark(c)
    pad = LOCKUP["clear"] * m
    out = [CONSTRUCTION_STYLE]
    lines, labels = [], []
    if stacked:
        width = max(w, m)
        mx, wx, wy = (width - m) / 2, (width - w) / 2, m + LOCKUP["stacked_gap"] * m
        height = wy + c
    else:
        width, mx, wx, wy = m + LOCKUP["gap"] * m + w, 0, m + LOCKUP["gap"] * m, (m - c) / 2
        height = m
    word = word.transform(1, 0, 0, 1, wx, wy)
    _, wy0, _, y1 = word.bounds
    box_top, box_bottom, box_right = min(0, wy0) - pad, max(height, y1) + pad, width + pad
    out.append(f'<rect class="ln g2 dash" x="{num(-pad)}" y="{num(box_top)}" width="{num(width + 2 * pad)}" height="{num(box_bottom - box_top)}"/>')
    lines += [((-pad, box_top), (box_right, box_top)), ((-pad, box_bottom), (box_right, box_bottom)),
              ((-pad, box_top), (-pad, box_bottom)), ((box_right, box_top), (box_right, box_bottom))]
    out.append(f'<rect x="{num(mx)}" width="{m}" height="{m}" rx="{num(TILE_RADIUS)}" style="fill:var(--bb-violet)"/>')
    out.append(f'<path style="fill:var(--bb-white)" d="{d_of(drawing().transform(1, 0, 0, 1, mx, 0))}"/>')
    out.append(f'<path fill="currentColor" d="{d_of(word)}"/>')

    def bracket(x0, y0, x1, y1):
        """A dimension line with a tick at each end."""
        lines.append(((x0, y0), (x1, y1)))
        if x0 == x1:
            ticks = ((x0 - 3, y0), (x0 + 3, y0)), ((x1 - 3, y1), (x1 + 3, y1))
        else:
            ticks = ((x0, y0 - 3), (x0, y0 + 3)), ((x1, y1 - 3), (x1, y1 + 3))
        lines.extend(ticks)
        out.append("".join(_line(*a, *b, "ln key") for a, b in ((((x0, y0), (x1, y1)),) + ticks)))

    def label(x, y, text, anchor="start"):
        labels.append((text, label_box(x, y, text, anchor)))
        cls = "lt" + {"start": "", "end": " end", "mid": " mid"}[anchor]
        out.append(f'<text class="{cls}" x="{num(x)}" y="{num(y)}">{text}</text>')

    t = 0.375 * LABEL   # half the cap height of a label: a label is centred on its bracket
    right = box_right + 6
    if stacked:
        bracket(right, m, right, wy)
        label(right + 6, (m + wy) / 2 + t, f'{LOCKUP["stacked_gap"]:.2f} M')
        bracket(right, wy, right, wy + c)
        label(right + 6, wy + c / 2 + t, f'cap {LOCKUP["stacked_cap"]:.2f} M')
        bracket(mx - 6, 0, mx - 6, m)
        label(mx - 12, m / 2 + t, "M", "end")
    else:
        bracket(-6, 0, -6, m)
        label(-12, m / 2 + t, "M", "end")
        yg = m + 5    # the gap between tile and name, under the tile and inside the clear space
        bracket(m, yg, wx, yg)
        label((m + wx) / 2, yg + 5 + 0.75 * LABEL, f'{LOCKUP["gap"]:.2f} M', "mid")
        bracket(right, wy, right, wy + c)
        label(right + 6, wy + c / 2 + t, f'cap {LOCKUP["cap"]:.2f} M')
        out.append(_line(m / 2, wy + c / 2, width, wy + c / 2, "ln g2 dash"))
        lines.append(((m / 2, wy + c / 2), (width, wy + c / 2)))
    name = "lockup-spec-stacked" if stacked else "lockup-spec"
    for text, box in labels:
        for line in lines:
            if crosses(box, line) and problems is not None:
                problems.append(f"{name}: the label '{text}' crosses a line of the figure")
    x0 = min([-pad] + [b[0] for _, b in labels]) - 4
    x1 = max([box_right] + [b[2] for _, b in labels]) + 4
    y0 = min([box_top] + [b[1] for _, b in labels]) - 4
    y1 = max([box_bottom] + [b[3] for _, b in labels]) + 4
    label_text = "Stacked lockup with its spacing rules" if stacked else "Horizontal lockup with its spacing rules"
    return svg(f"{num(x0)} {num(y0)} {num(x1 - x0)} {num(y1 - y0)}", "".join(out), label_text, ' class="mk lockup-spec"')


def lens_figure():
    """The lens of the mark as drawn, in the camera frame: cap, hole, ring and glass."""
    shape = minus(both(ellipse(*CAP), rect(-BIG, -BIG, BIG, HOUSING)), ellipse(*HOLE))
    shape = union(shape, ring_frame())
    x0, y0, x1, y1 = shape.bounds
    return svg(f"{num(x0 - .5)} {num(y0 - .5)} {num(x1 - x0 + 1)} {num(y1 - y0 + 1)}",
               f'<path fill="currentColor" d="{d_of(shape)}"/>', "The lens of the mark", ' class="lens-fig"')


# ---------------------------------------------------------------- share image
def share_html():
    m = SHARE["mark"]
    word, w = wordmark(LOCKUP["stacked_cap"] * GRID)
    _, _, _, y1 = word.bounds
    top = min(0, math.floor(word.bounds[1]))     # the dot of the i stands above the cap top
    k = m / GRID
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>BigBrotr share image</title>
<link rel="stylesheet" href="../tokens.css">
<link rel="stylesheet" href="../base.css">
<style>
  html, body {{ width: {SHARE['w']}px; height: {SHARE['h']}px; overflow: hidden; }}
  body {{ background: var(--bb-night); color: var(--bb-white); display: grid; place-items: center; }}
  .lock {{ display: grid; justify-items: center; }}
  .lock svg {{ display: block; }}
  .word {{ margin-top: {num(LOCKUP['stacked_gap'] * m + top * k)}px; }}
  p {{ margin-top: {num(0.2 * m)}px; font-size: var({SHARE['text']}); font-weight: 400; color: var(--bar-muted); letter-spacing: 0; }}
</style>
</head>
<body>
<div class="lock">
<svg width="{m}" height="{m}" viewBox="0 0 {GRID} {GRID}" aria-hidden="true">{tile("var(--bb-violet)").replace('fill="var(--bb-violet)"', 'style="fill:var(--bb-violet)"')}<path style="fill:var(--bb-white)" d="{d_of(drawing())}"/></svg>
<svg class="word" width="{num(w * k)}" height="{num((y1 - top) * k)}" viewBox="0 {num(top)} {num(w)} {num(y1 - top)}" role="img" aria-label="BigBrotr"><path style="fill:var(--bb-white)" d="{d_of(word)}"/></svg>
<p>{TAGLINE}</p>
</div>
</body>
</html>
"""


# ---------------------------------------------------------------- the identity section of foundations.html
FRAGMENT = STUDY / "foundations.html"


def inject(text, name, content, inline=False, by="tools/mark.py"):
    """Put content between every pair of markers with this name. An inline value (a number in a sentence)
    stands between its markers with no line break."""
    begin, end = f"<!-- {name}: begin (generated by {by}) -->", f"<!-- {name}: end -->"
    sep = "" if inline else "\n"
    out, rest = [], text
    while begin in rest:
        a = rest.index(begin) + len(begin)
        b = rest.index(end, a)
        out.append(rest[:a] + sep + content + sep)
        rest = rest[b:]
    return "".join(out) + rest


def segments(d):
    """The nodes of an SVG path: one for each segment and each close."""
    import re
    per = dict(m=2, l=2, h=1, v=1, c=6, s=4, q=4, t=2, a=7, z=0)
    n, cmd, count = 0, None, 0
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


def outside_view(name, text):
    """Every path of every SVG in the text lies inside the view box of its SVG (a clipped dot of the i was
    the defect that made this check)."""
    import re
    from fontTools.pens.boundsPen import BoundsPen
    from fontTools.svgLib.path import parse_path
    problems = []
    for m in re.finditer(r'<svg\b[^>]*\bviewBox="([^"]+)"[^>]*>(.*?)</svg>', text, re.S):
        vx, vy, vw, vh = (float(v) for v in m.group(1).split())
        for d in re.findall(r'<path\b[^>]*\sd="([^"]+)"', m.group(2)):
            pen = BoundsPen(None)
            parse_path(d, pen)
            if pen.bounds is None:
                continue
            x0, y0, x1, y1 = pen.bounds
            if x0 < vx - 0.01 or y0 < vy - 0.01 or x1 > vx + vw + 0.01 or y1 > vy + vh + 0.01:
                problems.append(f"{name}: a path ({num(x0)}, {num(y0)}, {num(x1)}, {num(y1)}) leaves the view box {m.group(1)}")
    return problems


def main(check=False):
    files = {
        "mark.svg": mark_svg("violet", "white"),
        "mark-white.svg": mark_svg("white", "violet"),
        "mark-night.svg": mark_svg("night", "white"),
        "glyph.svg": svg(glyph_view(), f'<path fill="currentColor" d="{d_of(drawing())}"/>'),
    }
    for name, spec in (("small", SMALL), ("small-16", SMALL16)):
        n, inner = spec["grid"], d_of(small(spec))
        for suffix, ground, fg in (("", "violet", "white"), ("-white", "white", "violet"), ("-night", "night", "white")):
            files[f"{name}{suffix}.svg"] = svg(f"0 0 {n} {n}", tile(COLOURS[ground], n, spec["radius"]) + f'<path fill="{COLOURS[fg]}" d="{inner}"/>')
    files["favicon.svg"] = files["small-16.svg"]
    files["wordmark.svg"] = wordmark_svg()
    files["lockup.svg"] = lockup("night")
    files["lockup-dark.svg"] = lockup("white")
    files["lockup-stacked.svg"] = lockup("night", stacked=True)
    files["lockup-stacked-dark.svg"] = lockup("white", stacked=True)
    files["construction.svg"] = construction()
    files["share.html"] = share_html()
    targets = {OUT / name: text for name, text in files.items()}
    problems = []
    if FRAGMENT.exists():
        frag = FRAGMENT.read_text()
        frag = inject(frag, "construction", construction().strip())
        frag = inject(frag, "construction-camera", construction_camera().strip())
        frag = inject(frag, "parts", parts_table())
        frag = inject(frag, "glyph", files["glyph.svg"].strip())
        frag = inject(frag, "wordmark", files["wordmark.svg"].strip())
        frag = inject(frag, "lockup-spec", lockup_spec(problems=problems).strip())
        frag = inject(frag, "lockup-spec-stacked", lockup_spec(stacked=True, problems=problems).strip())
        # the numbers of the redraw on the page come from the file, so that they cannot go stale
        frag = inject(frag, "mark-nodes", str(segments(d_of(drawing()))), inline=True)
        frag = inject(frag, "mark-bytes", f'{len(files["mark.svg"].encode()):,}', inline=True)
        frag = inject(frag, "lens", lens_figure().strip())
        targets[FRAGMENT] = frag
    for f, text in targets.items():
        problems += outside_view(f.name, text)
    if problems:
        print("\n".join(problems))
        return 1
    stale = []
    for f, text in targets.items():
        name = f.name
        if check:
            if not f.exists() or f.read_text() != text:
                stale.append(name)
        else:
            f.write_text(text)
    if check:
        if stale:
            print("stale: " + ", ".join(stale))
            return 1
        print("all files are current")
        return 0
    for name, text in files.items():
        print(f"{name:24} {len(text.encode()):6} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main(check="--check" in sys.argv))
