#!/usr/bin/env python3
"""Draw the charts of the BigBrotr specimen as SVG, the way the server will draw them.

USAGE (run from anywhere; paths are relative to this file)

    python3 tools/charts.py            inject every chart into every page that asks for it
    python3 tools/charts.py --check    exit 1 if a page would change, names an unknown chart, or repeats an id
    python3 tools/charts.py --palette  print the measured data palette (tokens.css), exit 1 if a floor fails
    python3 tools/charts.py --list     print the chart NAMEs

Pages: every *.html in design/study/ and design/study/product/.

HOW A PAGE ASKS FOR A CHART

    <!-- chart:arrival-event --><!-- /chart:arrival-event -->

Everything between the two markers is replaced. Each NAME has three forms:

    NAME           both forms; the page shows the wide one, and the narrow one when the chart's
                   own box is under 600 px wide (a CSS container query; no script)
    NAME-wide      the wide form only (fluid from about 600 px to any width)
    NAME-narrow    the narrow form only (made for a phone: 358 px of content at 390 px)

What the chunk holds: <figure class="chart"> with the SVG (classes only: no colour, no font
name), a key when the marks need one, the numbers as a table in <details>, and its own source
line <p class="src"> with the bb.* view, "as of" and a mockup tag. Do not add another source
line for the same figure. The page must load system/charts.css (after base.css).

The chart sits on --bg. On a --surface ground, put class "on-surface" on any ancestor so the
halo behind labels matches the ground.

NAMES (see --list): arrival-event, health-relay, rate-24h, rate-24h-method, ins-days,
coverage-relays, relays-per-event, rtt-relays, overlap-top, rounds-0527, rounds-0520,
spark-relays, meter-coverage, state-empty, state-unrecorded, state-error, and the drawn
mistakes and palette exhibits of data.html.

ADD A CHART: add an entry to CHARTS in tools/chart_data.py (copy one of the same "form"),
then put its markers in a page and run this script. Standard library only, Python 3.11+.
"""
import html
import math
import re
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import chart_data as D  # noqa: E402
import signs  # noqa: E402

PASS = signs.use("mark-ok", "ok") + " pass"     # the colour is on the mark, the word is in ink
FAIL = signs.use("mark-err", "err") + " fail"

TOOLS = Path(__file__).resolve().parent
STUDY = TOOLS.parent
TOKENS = STUDY / "system" / "tokens.css"
UTC = timezone.utc

# =====================================================================================
# colour measurement (the same model and floors as the data-viz validator)
# =====================================================================================
MACHADO = {
    "protan": [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]],
    "deutan": [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.011820, 0.042940, 0.968881]],
    "tritan": [[1.255528, -0.076749, -0.178779], [-0.078411, 0.930809, 0.147602], [0.004733, 0.691367, 0.303900]],
}
VISIONS = ["normal", "protan", "deutan", "tritan"]
VISION_NAME = {"normal": "Normal vision", "protan": "Protanopia", "deutan": "Deuteranopia", "tritan": "Tritanopia"}
FLOOR = {"normal": 15.0, "protan": 8.0, "deutan": 8.0, "tritan": 8.0}   # OKLab ΔE ×100
FLOOR_SHAPED = 6.0      # CVD floor when the marks also differ by shape (methods)
FLOOR_RAMP = 8.0        # a ramp step and a categorical colour never share a chart, but must not look the same
ACCENT_HUE = 25.0       # one violet: a categorical colour keeps this many degrees of hue from the accent
BAND = {"light": (0.43, 0.78), "dark": (0.48, 0.70)}
CHROMA = 0.10
MARK = 3.0
CAT = ["d1", "d2", "d3", "d4", "d5", "d6", "d-other"]
MEANING = {"d1": "live", "d2": "req", "d3": "neg", "d4": "import", "d5": "clearnet", "d6": "tor", "d-other": "every other value"}
DIMENSION = {"d1": "method", "d2": "method", "d3": "method", "d4": "method", "d5": "network", "d6": "network", "d-other": "the rest"}
GROUPS = [("methods", ["d1", "d2", "d3", "d4"], True), ("networks", ["d5", "d6", "d-other"], False)]
RAMP = ["q1", "q2", "q3", "q4", "q5"]
STATES = ["ok", "warn", "err", "accent"]


def _s2l(c):
    return c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4


def _lin(h):
    h = h.strip().lstrip("#")
    return tuple(_s2l(int(h[i:i + 2], 16) / 255) for i in (0, 2, 4))


def luminance(h):
    r, g, b = _lin(h)
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def contrast(a, b):
    x, y = sorted((luminance(a), luminance(b)), reverse=True)
    return (x + 0.05) / (y + 0.05)


def _oklab(r, g, b):
    l_ = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b) ** (1 / 3)
    m_ = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b) ** (1 / 3)
    s_ = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b) ** (1 / 3)
    return (0.2104542553 * l_ + 0.7936177850 * m_ - 0.0040720468 * s_,
            1.9779984951 * l_ - 2.4285922050 * m_ + 0.4505937099 * s_,
            0.0259040371 * l_ + 0.7827717662 * m_ - 0.8086757660 * s_)


def _sim(h, kind):
    r, g, b = _lin(h)
    if kind == "normal":
        return r, g, b
    m = MACHADO[kind]
    return tuple(max(0.0, min(1.0, m[i][0] * r + m[i][1] * g + m[i][2] * b)) for i in range(3))


def delta_e(a, b, kind="normal"):
    return 100 * math.dist(_oklab(*_sim(a, kind)), _oklab(*_sim(b, kind)))


def oklch(h):
    lab = _oklab(*_lin(h))
    return lab[0], math.hypot(lab[1], lab[2]), math.degrees(math.atan2(lab[2], lab[1])) % 360


def _block(css, start):
    i = css.index(start)
    j = css.index("{", i)
    depth, k = 0, j
    while True:
        depth += {"{": 1, "}": -1}.get(css[k], 0)
        if depth == 0:
            return css[j + 1:k]
        k += 1


def _decls(body):
    body = re.sub(r"/\*.*?\*/", "", body, flags=re.S)
    return dict((k, v.strip()) for k, v in re.findall(r"--([a-z0-9-]+)\s*:\s*([^;]+);", body))


def themes():
    css = TOKENS.read_text()
    light = _decls(_block(css, ':root, [data-theme="light"] {'))
    media = _decls(_block(css, ':root:not([data-theme="light"]) {'))
    forced = _decls(_block(css, '\n[data-theme="dark"] {'))
    return {"light": light, "dark": {**light, **forced}}, media == forced


def measure():
    """Every figure of the data palette, per theme. Used by --palette and by the page."""
    out = {}
    th, same = themes()
    for name, t in th.items():
        cols = {k: t[k] for k in CAT}
        rows = []
        for k in CAT:
            L, C, H = oklch(cols[k])
            near = min(((delta_e(cols[k], t[s]), s) for s in STATES))
            ha = oklch(t["accent"])[2]
            rows.append({"token": k, "hex": cols[k], "L": L, "C": C, "H": H, "bg": contrast(cols[k], t["bg"]),
                         "accent_hue": min(abs(H - ha), 360 - abs(H - ha)),
                         "surface": contrast(cols[k], t["surface"]), "state": near,
                         "band": BAND[name][0] <= L <= BAND[name][1] or k == "d-other",
                         "chroma": C >= CHROMA or k == "d-other"})
        mats = {v: [[delta_e(cols[a], cols[b], v) if a != b else None for b in CAT] for a in CAT] for v in VISIONS}

        def worst(pairs, vis):
            return min((mats[vis][CAT.index(a)][CAT.index(b)], a, b) for a, b in pairs)
        adj = [(CAT[i], CAT[i + 1]) for i in range(len(CAT) - 1)]
        allp = [(CAT[i], CAT[j]) for i in range(len(CAT)) for j in range(i + 1, len(CAT))]
        checks = []
        for v in VISIONS:
            w = worst(adj, v)
            checks.append(("adjacent slots", v, w, FLOOR[v]))
        for g, members, shaped in GROUPS:
            pairs = [(members[i], members[j]) for i in range(len(members)) for j in range(i + 1, len(members))]
            for v in VISIONS:
                fl = FLOOR[v] if v == "normal" or not shaped else FLOOR_SHAPED
                checks.append((f"all pairs of the {g}", v, worst(pairs, v), fl))
        for v in VISIONS:
            checks.append(("all 21 pairs (reported)", v, worst(allp, v), None))
        checks.append(("ramp steps vs categorical colours", "normal",
                       min((delta_e(t[q], cols[k]), q, k) for q in RAMP for k in CAT), FLOOR_RAMP))
        ramp = [{"token": q, "hex": t[q], "L": oklch(t[q])[0], "H": oklch(t[q])[2],
                 "surface": contrast(t[q], t["surface"]), "bg": contrast(t[q], t["bg"])} for q in RAMP]
        for r in ramp:
            r["text_token"] = f"{r['token']}-ink"
            r["text"] = contrast(t[r["text_token"]], r["hex"])
        out[name] = {"rows": rows, "mats": mats, "checks": checks, "ramp": ramp, "theme": t}
    out["_same_dark"] = same
    return out


def palette_failures(m):
    fails = []
    if not m["_same_dark"]:
        fails.append("tokens.css: the two dark blocks differ")
    for name in ("light", "dark"):
        for r in m[name]["rows"]:
            if min(r["bg"], r["surface"]) < MARK:
                fails.append(f"{name} --{r['token']}: contrast {min(r['bg'], r['surface']):.2f} < 3")
            if not r["band"]:
                fails.append(f"{name} --{r['token']}: L {r['L']:.3f} outside {BAND[name]}")
            if not r["chroma"]:
                fails.append(f"{name} --{r['token']}: C {r['C']:.3f} < {CHROMA}")
            if r["C"] >= 0.05 and r["accent_hue"] < ACCENT_HUE:
                fails.append(f"{name} --{r['token']}: hue {r['accent_hue']:.0f}° from the accent < {ACCENT_HUE:g}°")
            if r["token"] != "d-other" and r["state"][0] < FLOOR["normal"]:
                fails.append(f"{name} --{r['token']}: ΔE {r['state'][0]:.1f} to --{r['state'][1]} < 15")
        for what, v, (d, a, b), fl in m[name]["checks"]:
            if fl is not None and d < fl:
                fails.append(f"{name} {what} {v}: {a}–{b} ΔE {d:.1f} < {fl:g}")
        ramp = m[name]["ramp"]
        Ls = [r["L"] for r in ramp]
        mono = all(Ls[i] > Ls[i + 1] for i in range(4)) if name == "light" else all(Ls[i] < Ls[i + 1] for i in range(4))
        if not mono:
            fails.append(f"{name} ramp: lightness is not monotone")
        if min(abs(Ls[i] - Ls[i + 1]) for i in range(4)) < 0.06:
            fails.append(f"{name} ramp: two steps closer than ΔL 0.06")
        end = ramp[0]
        if end["surface"] < 2.0:
            fails.append(f"{name} ramp: --q1 at {end['surface']:.2f}:1 on --surface, under 2:1")
        for r in ramp:
            if r["text"] < 4.5:
                fails.append(f"{name} ramp: text on --{r['token']} at {r['text']:.2f}:1 < 4.5")
    return fails


def print_palette():
    m = measure()
    for name in ("light", "dark"):
        t = m[name]
        print(f"\n{name} theme  (bg {t['theme']['bg']}, surface {t['theme']['surface']})")
        print(f"  {'token':8} {'hex':8} {'meaning':18} {'L':>5} {'C':>5} {'H':>4} {'bg':>5} {'surf':>5}  nearest state")
        for r in t["rows"]:
            print(f"  --{r['token']:6} {r['hex']:8} {MEANING[r['token']]:18} {r['L']:5.3f} {r['C']:5.3f} {r['H']:4.0f} "
                  f"{r['bg']:5.2f} {r['surface']:5.2f}  ΔE {r['state'][0]:4.1f} to --{r['state'][1]}  hue {r['accent_hue']:3.0f}° from accent")
        print("  separation (OKLab ΔE ×100):")
        for what, v, (d, a, b), fl in t["checks"]:
            flag = "" if fl is None else ("pass" if d >= fl else "FAIL")
            fls = "" if fl is None else f"floor {fl:g}"
            print(f"    {what:26} {v:7} worst {a}–{b:8} {d:5.1f}  {fls:9} {flag}")
        print("  ramp:")
        for r in t["ramp"]:
            print(f"    --{r['token']} {r['hex']}  L {r['L']:.3f}  on surface {r['surface']:.2f}  on bg {r['bg']:.2f}  "
                  f"text --{r['text_token']} {r['text']:.2f}")
    fails = palette_failures(m)
    print("\n" + ("passes these measured floors" if not fails else "FAIL\n  " + "\n  ".join(fails)))
    return 1 if fails else 0


# =====================================================================================
# formats
# =====================================================================================
def esc(s):
    return html.escape(str(s), quote=True)


def n(v):
    return f"{v:,}"


def utc(ts, ms=False):
    s = ts.strftime("%Y-%m-%d %H:%M:%S")
    if ms:
        s += f".{ts.microsecond // 1000:03d}"
    return s + " UTC"


def offset(s):
    if s == 0:
        return "first"
    if s < 60:
        return f"+{s:.3f} s"
    m, sec = divmod(round(s), 60)
    if m < 60:
        return f"+{m} min {sec} s" if sec else f"+{m} min"
    h, m = divmod(m, 60)
    if h >= 24:
        return f"+{h // 24} d {h % 24} h"
    return f"+{h} h {m} min"


def ms(sec):
    return f"{sec * 1000:,.0f}" if sec < 10 else f"{sec:,.1f}"


def ms_unit(sec):
    """An rtt is always in ms: 164 ms, 1,940 ms."""
    return f"{sec * 1000:,.0f}", "ms"


def cut(s, k):
    return s if len(s) <= k else s[:k - 1] + "…"


def pc(f):
    return f"{f * 100:.4f}".rstrip("0").rstrip(".") + "%"


def num(f):
    return f"{f:.2f}".rstrip("0").rstrip(".")


def nice_max(v, ticks=4):
    """The smallest round top >= v with about `ticks` steps (between ticks - 1 and ticks + 1)."""
    best = None
    for e in range(int(math.floor(math.log10(v))) - 2, int(math.floor(math.log10(v))) + 2):
        for m in (1, 2, 2.5, 5):
            step = m * 10 ** e
            k = math.ceil(v / step - 1e-9)
            if max(2, ticks - 1) <= k <= ticks + 1:
                cand = (k * step, abs(k - ticks), step)
                if best is None or cand[:2] < best[:2]:
                    best = cand
    return best[0], best[2]


def text_w(s, size=12, mono=True):
    return len(s) * size * (0.5 if mono else 0.56)


# =====================================================================================
# SVG helpers. Positions along x are fractions of the plot (0..1), written as percent;
# the plot box is the SVG content box, its padding holds the labels (overflow is visible).
# =====================================================================================
def attrs(**kw):
    out = []
    for k, v in kw.items():
        if v is None or v is False:
            continue
        k = {"cls": "class", "href": "href"}.get(k, k.rstrip("_").replace("_", "-"))
        out.append(f'{k}="{esc(v)}"')
    return " ".join(out)


def T(name, inner="", **kw):
    a = attrs(**kw)
    return f"<{name}{' ' + a if a else ''}>{inner}</{name}>" if inner != "" or name in ("text", "g", "svg", "tspan", "title", "pattern", "defs", "a") \
        else f"<{name}{' ' + a if a else ''}/>"


def title(s):
    return T("title", esc(s))


def txt(x, y, s, cls, anchor=None, dx=None, dy=None, raw=False):
    return T("text", s if raw else esc(s), x=x, y=num(y), cls=cls, text_anchor=anchor, dx=dx, dy=dy)


def span(s, cls):
    return T("tspan", esc(s), cls=cls)


def hline(y, x0="0", x1="100%", cls="grid"):
    return T("line", x1=x0, x2=x1, y1=num(y), y2=num(y), cls=cls)


def vline(x, y0, y1, cls="grid"):
    return T("line", x1=x, x2=x, y1=num(y0), y2=num(y1), cls=cls)


def wrap(text, maxch):
    """Split text into lines of at most maxch characters, at spaces."""
    out, cur = [], ""
    for w in text.split(" "):
        if cur and len(cur) + 1 + len(w) > maxch:
            out.append(cur)
            cur = w
        else:
            cur = f"{cur} {w}" if cur else w
    return out + [cur]


def lines(x, y, text, cls, maxch, step=14):
    """Text in lines of at most maxch characters; returns (svg, number of lines)."""
    ls = wrap(text, maxch)
    return "".join(T("text", esc(l), x=x, y=num(y + i * step), cls=cls) for i, l in enumerate(ls)), len(ls)


def plated(x, y, s, cls, anchor=None, dx=0, size=12, mono=False):
    """Text on a solid ground: a rect in the chart ground colour behind it, for words on a hatch."""
    w = len(s) * size * (0.6 if mono else 0.5) + 10      # a little wider than the text face measures (about 0.47 em)
    left = {"end": -w + 5, "middle": -w / 2}.get(anchor, -5) + float(dx or 0)
    if anchor is None and x in ("0%", "0") and 0 < left < 6:   # no sliver of hatch before the ground at the plot edge
        w, left = w + left, 0
    xx = x if x.endswith("%") else f"{x}px"
    rect = T("rect", "", style=f"x:calc({xx} + {num(left)}px);width:{num(w)}px", y=num(y - size + 1), height=num(size + 5), cls="plate")
    return rect + txt(x, y, s, cls, anchor, dx=dx or None)


def spread(ys, gap, lo=-1e9, hi=1e9):
    """The collision step: move label positions apart until each pair is at least `gap` px apart, inside lo..hi.
    `ys` is a list of numbers; returns the new list in the same order."""
    order = sorted(range(len(ys)), key=lambda k: ys[k])
    v = [ys[k] for k in order]
    for k in range(1, len(v)):
        v[k] = max(v[k], v[k - 1] + gap)
    if v and v[-1] > hi:
        v[-1] = hi
        for k in range(len(v) - 2, -1, -1):
            v[k] = min(v[k], v[k + 1] - gap)
    if v and v[0] < lo:
        v[0] = lo
        for k in range(1, len(v)):
            v[k] = max(v[k], v[k - 1] + gap)
    out = [0.0] * len(ys)
    for k, i in enumerate(order):
        out[i] = v[k]
    return out


def at(x, y, inner, cls=None, tip=None, dx=0):
    """Draw `inner` around the point (x, y): x is a percent, y is px, dx moves it in px. Shapes use local px."""
    if dx:
        inner = f'<g transform="translate({num(dx)} 0)">{inner}</g>'
    return T("svg", (title(tip) if tip else "") + inner, x=x, y=num(y), width="1", height="1", overflow="visible", cls=cls)


def span_rect(f0, f1, y, h, cls, inset=(0, 0), fill=None, tip=None):
    """A rectangle from fraction f0 to f1 of the plot, with px insets on its two sides."""
    l, r = inset
    st = f"x:calc({pc(f0)} + {num(l)}px);width:max(0px, calc({pc(f1 - f0)} - {num(l + r)}px))"
    return T("rect", title(tip) if tip else "", style=st, y=num(y), height=num(h), cls=cls, fill=fill)


def pattern(uid):
    return (f'<defs><pattern id="pat-{uid}" width="5" height="5" patternUnits="userSpaceOnUse" '
            f'patternTransform="rotate(45)"><line x1="0" y1="0" x2="0" y2="5" class="hl"/></pattern></defs>')


def hatch(uid):
    return f"url(#pat-{uid})"


def svg(inner, h, pad=(0, 0), cls="", label="", uid=""):
    pl, pr = pad
    style = f"padding:0 {pr}px 0 {pl}px" if (pl or pr) else None
    return (f'<svg class="ch {cls}" width="100%" height="{num(h)}"' + (f' style="{style}"' if style else "") +
            f' role="img" aria-label="{esc(label)}">' + pattern(uid) + inner + "</svg>")


SHAPE = {
    "live": '<circle r="5" class="mk"/>',
    "req": '<rect x="-4.5" y="-4.5" width="9" height="9" class="mk"/>',
    "neg": '<path d="M0 -6.2L6.2 0 0 6.2-6.2 0Z" class="mk"/>',
    "import": '<path d="M0 -5.8L6 4.6H-6Z" class="mk"/>',
}


def lens(kind, r=4.6):
    """The four lens forms, drawn around 0,0."""
    if kind == "full":
        return f'<circle r="{r + .6}" class="ln-full"/>'
    if kind == "ring":
        return f'<circle r="{r}" class="ln-ring"/>'
    if kind == "dots":
        return f'<circle r="{r}" class="ln-dots"/>'
    if kind == "half":
        return f'<circle r="{r}" class="ln-ring"/><path d="M0 {-r}A{r} {r} 0 0 0 0 {r}Z" class="ln-full"/>'
    return ""


def axis_time(ticks, y, cls="tick"):
    out = []
    for f, lab, anchor in ticks:
        out.append(vline(pc(f), y, y + 4, "axis"))
        lines = lab.split("\n")
        out.append(txt(pc(f), y + 16, lines[0], cls, anchor))
        if len(lines) > 1:
            out.append(txt(pc(f), y + 29, lines[1], cls + " sub", anchor))
    return "".join(out)


def table(head, rows, num_cols=(), caption=None, cls="tbl dense"):
    th = "".join(f'<th{" class=\"num\"" if i in num_cols else ""}>{h}</th>' for i, h in enumerate(head))
    body = []
    for r in rows:
        tds = []
        for i, c in enumerate(r):
            if isinstance(c, tuple):            # (html, class)
                tds.append(f'<td class="{c[1]}">{c[0]}</td>')
            else:
                tds.append(f'<td{" class=\"num\"" if i in num_cols else ""}>{c}</td>')
        body.append("<tr>" + "".join(tds) + "</tr>")
    cap = f"<caption>{caption}</caption>" if caption else ""
    return f'<div class="scroll-x"><table class="{cls}">{cap}<thead><tr>{th}</tr></thead><tbody>{"".join(body)}</tbody></table></div>'


def state_html(kind, word, value=True):
    """A lens and a word. value=True: a stored value of a closed list (mono by default in base.css); False: a free phrase (.w)."""
    cls = {"full": "ok", "half": "part", "ring": "none", "dots": "unknown", "muted": "plain"}[kind]
    return f'<span class="state {cls}{"" if value else " w"}">{signs.state_sign(cls)}{esc(word)}</span>'


def u(v, unit):
    return f'{v} <span class="unit">{unit}</span>'


# =====================================================================================
# form 1: the arrival strip (the provenance of one event)
# =====================================================================================
TAU = 0.1        # the scale is log10(1 + t / 0.1 s): linear near 0, logarithmic from about 1 s
ENDS = [(1, "1 s"), (10, "10 s"), (60, "1 min"), (120, "2 min"), (300, "5 min"), (600, "10 min"), (1800, "30 min"),
        (3600, "1 h"), (6 * 3600, "6 h"), (86400, "1 d"), (7 * 86400, "7 d"), (30 * 86400, "30 d")]
LOG_TICKS = [(0, "0"), (0.1, "0.1 s"), (1, "1 s"), (10, "10 s"), (60, "1 min"), (600, "10 min"), (3600, "1 h"),
             (86400, "1 d"), (7 * 86400, "7 d")]


def symlog(s):
    return math.log10(1 + s / TAU)


def relay_href(relay):
    """The page of a relay: /relays/wss/HOST or /relays/ws/HOST."""
    if relay.startswith("ws://"):
        return "/relays/ws/" + relay[5:]
    return "/relays/wss/" + relay.split("://")[-1]


def row_open(uid, i, relay, d, y, h, PL, PR, lab_y, lab, lab_w):
    """The start of one row: its id (the URL can name it: :target), the violet band of a selected row (inside
    the chart box), and the relay name as a link with its focus ring."""
    cls = "row" + (" is-sel" if d.get("sel") == relay else "") + (" kf" if d.get("focus") == relay else "")
    rid = f"{uid}-{re.sub(r'[^a-z0-9.-]', '-', relay.split('://')[-1])[:40]}"
    band = (T("rect", "", style=f"x:{num(-PL)}px;width:calc(100% + {num(PL + PR)}px)", y=num(y), height=num(h), cls="rowband")
            + T("rect", "", style=f"x:{num(-PL)}px;width:2px", y=num(y), height=num(h), cls="rowbar"))
    ring = T("rect", "", style=f"x:{num(-PL + 2)}px;width:{num(lab_w * 1.08 + 8)}px", y=num(lab_y - 14), height="19", rx="2", cls="lfocus")
    link = (f'<a href="{esc(relay_href(relay))}">{ring}'
            + T("text", title(relay) + esc(lab), x=num(-PL + 6), y=num(lab_y), cls="lab") + "</a>")
    return f'<g class="{cls}" id="{esc(rid)}">' + band + link


def arrival_scale(rows, extra=0):
    top = max([r[3] for r in rows if r[3] is not None] + [extra, 0.0])
    end, end_lab = next(e for e in ENDS if e[0] >= top * 1.15)
    span_ = symlog(end)
    ticks = [(s, lab) for s, lab in LOG_TICKS if s < end and symlog(end) - symlog(s) > 0.12 * span_] + [(end, end_lab)]
    minors = []
    for dec in (0.1, 1, 10, 100, 1000, 10000, 100000):
        for k in range(2, 10):
            s = dec * k
            if s < end:
                minors.append(symlog(s) / span_)
    return (lambda s: symlog(s) / span_), ticks, minors


def arrival_state(d, uid, narrow):
    """An arrival chart that cannot draw sightings: it says why, and draws nothing that could read as absence."""
    k = d["state"]
    if k == "error":
        return ('<div class="notice err ch-state">' + signs.use("mark-err", "mark err") + '<span class="sr">Error: </span><div><p><b>The engine does not answer.</b> '
                'ClickHouse at <code>http://clickhouse:8123</code> refused the connection at 09:14:03 UTC.</p>'
                '<p>No sighting is drawn: an empty strip would read as "no relay had it". Ways forward: <code>bigbrotr doctor</code></p></div></div>')
    H = 132
    msg, lines_ = {"index": ("Cannot say now.", ["The id index is being rebuilt: 62 %.", "No sighting is drawn until it is complete."]),
                   "empty": ("No relay collected yet.", ["The first census round has not ended,", "so BigBrotr has not looked at any relay."])}[k]
    w = max([text_w(msg, 15, False)] + [text_w(s, 12, False) * 0.9 for s in lines_]) + 28
    out = [T("rect", "", x="0", y="6", width="100%", height=num(H - 34), fill=hatch(uid), cls="hatchbox"),
           T("rect", "", style=f"x:calc(50% - {num(w / 2)}px);width:{num(w)}px", y="24", height="62", cls="plate"),
           txt("50%", 44, msg, "msg", "middle")]
    out += [txt("50%", 62 + 15 * i, s, "note", "middle") for i, s in enumerate(lines_)]
    out.append(hline(H - 27.5, "0", "100%", "axis"))
    out.append(T("text", esc("time since the first sighting, log scale"), x="0", y=num(H - 6), cls="axt"))
    return svg("".join(out), H, (0, 0), "ch-arrival" + (" n" if narrow else ""), msg, uid)


def arrival(d, uid, narrow):
    if d.get("state"):
        return arrival_state(d, uid, narrow)
    rows = d["rows"]
    unrec = d.get("unrecorded")                     # (from s, to s, words): a time with no provenance, hatched over every row
    f, ticks, minors = arrival_scale(rows, unrec[1] if unrec else 0)
    origin = d.get("origin", "first")
    t_origin = d["first_seen"] if origin == "first" else d["created_at"]
    axis_words = (f"time since the first sighting ({t_origin:%H:%M:%S}.{t_origin.microsecond // 1000:03d} UTC), log scale" if origin == "first"
                  else f"time since created_at ({utc(t_origin)}), log scale")
    out = []
    if not narrow:
        labels = [cut(r[0], 26) for r in rows]
        PL = int(max(text_w(s, 13) for s in labels)) + 28
        PR = 132
        RH, TOP = 30, 6
        H = TOP + RH * len(rows) + 50
        base = TOP + RH * len(rows) + 4
        for s, lab in ticks:
            out.append(vline(pc(f(s)), TOP, base, "grid"))
        for i, (relay, cov, method, off, note) in enumerate(rows):
            yc = TOP + i * RH + RH / 2
            yl = math.floor(yc) + .5
            if cov == "more":                       # the rows that are cut: one line that counts them
                out.append(T("text", esc(relay), x=num(-PL + 6), y=num(yc + 4.5), cls="word lab-more"))
                out.append(plated("0%", yc + 4.5, note, "note", None, dx=8) if unrec else txt("0", yc + 4.5, note, "note", None, dx=8))
                continue
            out.append(row_open(uid + "w", i, relay, d, TOP + i * RH, RH, PL, PR, yc + 4.5, labels[i], text_w(labels[i], 13)))
            if unrec:                               # the time with no provenance, hatched on the strip of every row
                out.append(span_rect(f(unrec[0]), f(unrec[1]), yl - 8, 16, "hatchbox", (0, 0), hatch(uid), unrec[2]))
            if cov == "seen":
                x = f(off)
                out.append(hline(yl, "0", "100%", "track"))
                out.append(hline(yl, "0", pc(x), "lead"))
                when = d["first_seen"] if origin == "first" else d["created_at"]
                tip = f"{relay} · {method} · first seen {utc(when + timedelta(seconds=off), True)} · {offset(off)}"
                out.append(at(pc(x), yl, SHAPE[method], f"c-{method}", tip))
                out.append(txt("100%", yc + 4.5, offset(off), "val", "end", dx=PR - 46))
                out.append(txt("100%", yc + 4.5, method, "meth", None, dx=PR - 38))
                if note:
                    out.append(txt(pc(x), yc + 4, note, "note halo", "end", dx=-12))
            elif cov == "not_seen":
                out.append(hline(yl, "0", "100%", "track"))
                out.append(txt("0", yc + 4, note, "note halo", None, dx=8))
                out.append(at("100%", yl, lens("ring"), "st-none", f"{relay} · not_seen: a req session ended ok over created_at", dx=24))
                out.append(T("text", esc("not_seen"), x="100%", y=num(yc + 4.5), dx="34", cls="meth"))
            else:
                out.append(T("rect", "", x="0", y=num(yl - 8), width="100%", height="16", fill=hatch(uid), cls="hatchbox"))
                out.append(plated("0%", yc + 4, note, "note", None, dx=8))
                out.append(at("100%", yl, lens("dots"), "st-unknown", f"{relay} · unknown · {note}", dx=24))
                out.append(T("text", esc("unknown"), x="100%", y=num(yc + 4.5), dx="34", cls="meth"))
            out.append("</g>")
        if unrec:                                   # its words on a solid ground, once, on the strip of the first row
            a, b, words = unrec
            out.append(plated(pc(f(a)), TOP + RH / 2 + 4, words, "note", None, dx=8))
        out.append(hline(base + .5, "0", "100%", "axis"))
        for mf in minors:
            out.append(vline(pc(mf), base + .5, base + 3.5, "axis minor"))
        out.append(axis_time([(f(s), lab, "middle") for s, lab in ticks], base + .5))
        out.append(T("text", esc(axis_words), x=-PL, y=num(H - 4), cls="axt"))
        return svg("".join(out), H, (PL, PR), "ch-arrival", "Arrival strip: when each relay first had the event", uid)
    # narrow: the relay and the figures on one line, the strip under them
    RH, TOP = 40, 4
    y = TOP
    tk = [(s, lab) for s, lab in ticks if lab not in ("0.1 s",)]
    body, top_rows = [], TOP
    for i, (relay, cov, method, off, note) in enumerate(rows):
        hgt = RH
        lab = cut(relay, 30)
        ys = math.floor(y + 27) + .5
        if cov == "more":
            t, k = lines("0", y + 14, f"{relay}: {note}", "note", 54)
            body.append(t)
            y += 14 * k + 10
            continue
        k_note = len(wrap(note, 54)) if note else 0
        row_h = hgt + (k_note * 14 + 6 if note else 0)
        body.append(row_open(uid + "n", i, relay, d, y, row_h, 0, 0, y + 13, lab, text_w(lab, 13)))
        if unrec:
            body.append(span_rect(f(unrec[0]), f(unrec[1]), ys - 6, 12, "hatchbox", (0, 0), hatch(uid), unrec[2]))
        if cov == "seen":
            x = f(off)
            body.append(T("text", span(offset(off), "val") + span("  " + method, "meth"), x="100%", y=num(y + 13), text_anchor="end"))
            body.append(hline(ys, "0", "100%", "track"))
            body.append(hline(ys, "0", pc(x), "lead"))
            body.append(at(pc(x), ys, SHAPE[method], f"c-{method}", f"{relay} · {method} · {offset(off)}"))
        elif cov == "not_seen":
            body.append(T("text", esc("not_seen"), x="100%", y=num(y + 13), text_anchor="end", cls="meth"))
            body.append(at("100%", y + 9, lens("ring", 4), "st-none", None, dx=-56))
            body.append(hline(ys, "0", "100%", "track"))
        else:
            body.append(T("text", esc("unknown"), x="100%", y=num(y + 13), text_anchor="end", cls="meth"))
            body.append(at("100%", y + 9, lens("dots", 4), "st-unknown", None, dx=-56))
            body.append(T("rect", "", x="0", y=num(ys - 6), width="100%", height="12", fill=hatch(uid), cls="hatchbox"))
        if note:                       # the note sits right under its strip; more room before the next row
            t, _ = lines("0", ys + 17, note, "note", 54)
            body.append(t)
        body.append("</g>")
        y += row_h
    if unrec:
        a, b, words = unrec
        t, k = lines("0", y + 12, "hatched, " + words, "note", 54)
        body.append(t)
        y += 14 * k + 6
    base = y + 2
    body.append(hline(base + .5, "0", "100%", "axis"))
    body.append(axis_time([(f(s), lab, "start" if s == 0 else ("end" if (s, lab) == tk[-1] else "middle")) for s, lab in tk], base + .5))
    body.append(txt("0", base + 34, axis_words.split(" (")[0] + ", log scale", "axt"))
    return svg("".join(body), base + 40, (0, 0), "ch-arrival n", "Arrival strip", uid)


def arrival_parts(d):
    if d.get("state"):
        return {"caption": d.get("caption", "")}
    origin = d["first_seen"] if d.get("origin", "first") == "first" else d["created_at"]
    rows = []
    for relay, cov, method, off, note in d["rows"]:
        if cov == "more":
            rows.append([esc(relay), ("–", "w"), "–", "–", "–", ("–", "w"), (esc(note), "w muted")])
            continue
        word = {"seen": state_html("full", "seen"), "not_seen": state_html("ring", "not_seen"),
                "unknown": state_html("dots", "unknown")}[cov]
        reason = "<code>no_session</code>" if cov == "unknown" else "–"
        rows.append([f"<code>{esc(relay)}</code>" if len(relay) > 40 else esc(relay), (word, "w"), method or "–",
                     utc(origin + timedelta(seconds=off), True) if off is not None else "–",
                     offset(off) if off is not None else "–", (reason, "w"), (esc(note or ""), "w muted")])
    cap = d.get("caption") or (
        f"Event created_at {utc(d['created_at'])}; first sighting {utc(d['first_seen'], True)}. The axis starts at 0, the first "
        "sighting: the scale log10(1 + t / 0.1 s) is defined at 0, so 0 has a place on it. The table holds every time.")
    return {"table": table(["Relay", "Coverage", "Method", "First seen", "Offset", "Reason", "Note"], rows, num_cols=(4,)),
            "caption": cap}


# =====================================================================================
# form 4: the health of one relay (checks per day, round trip time)
# =====================================================================================
def day_form(c):
    known = c["ok"] + c["fail"]
    if c["skip"] and not known:
        return "skip"
    if known == 0:
        return "dots"
    if c["fail"] == 0:
        return "full"
    if c["ok"] == 0:
        return "ring"
    return "half"


OKPAD = 3     # an ok cell is 6 px lower than a problem cell: ok is quiet, a problem stands out


def health_cells(d, uid, i, c, y, h, nd):
    """One day of one check: the lens form of its rounds; unknown hours hatched in place."""
    f0, f1 = i / nd, (i + 1) / nd
    w = f1 - f0
    form = day_form(c)
    day = d["days"][i]
    unk = c["unknown"] - c.get("noround", 0)
    if c.get("noround") and not (c["ok"] or c["fail"] or c["skip"] or unk):
        tip = f"{day:%Y-%m-%d} · {c['why']}"
    else:
        tip = (f"{day:%Y-%m-%d} · ok {c['ok']} · fail {c['fail']} · skip {c['skip']} · unknown {unk}"
               + (f" · {c['why']}" if c.get("why") else f" · reason {c['reason']}" if c["reason"] else ""))
    out = []
    until = c.get("until", 24)
    if form in ("dots", "skip"):
        out.append(span_rect(f0, f0 + w * until / 24, y, h, "cell-dots", (1, 1 if until == 24 else 0), hatch(uid), tip))
        return "".join(out)
    if form == "full":
        spans = sorted(c["spans"])
        cur = 0.0
        segs = []
        for a, b in spans:
            if a > cur:
                segs.append((cur, a, "ok"))
            segs.append((a, b, "unk"))
            cur = b
        if cur < until:
            segs.append((cur, until, "ok"))
        for a, b, kind in segs:
            l = 1 if a == 0 else 0
            r = 1 if b == 24 else 0
            if kind == "ok":
                out.append(span_rect(f0 + w * a / 24, f0 + w * b / 24, y + OKPAD, h - 2 * OKPAD, "cell-full", (l, r), None, tip))
            else:
                out.append(span_rect(f0 + w * a / 24, f0 + w * b / 24, y, h, "cell-dots", (l, r), hatch(uid), tip))
        return "".join(out)
    if form == "ring":
        return span_rect(f0, f1, y + .75, h - 1.5, "cell-ring", (1.75, 1.75), None, tip)
    # half: some rounds failed
    return (span_rect(f0, f1, y + .5, h - 1, "cell-half", (1.5, 1.5), None, tip)
            + span_rect(f0, f1, y + h / 2, h / 2, "cell-halffill", (1, 1), None, tip))


def health(d, uid, narrow):
    days, checks = d["days"], d["checks"]
    nd = len(days)
    PL = 92 if not narrow else 86
    PR = 0 if narrow else 96
    CH, RH = 14, 19
    out = []
    y = 4
    for ci, ck in enumerate(checks):
        if ck in d["host"] and checks[ci - 1] not in d["host"]:
            y += 8
        row = d["cells"][ck]
        out.append(T("text", esc(ck), x=-PL, y=num(y + 11), cls="lab sm"))
        for i, c in enumerate(row):
            out.append(health_cells(d, uid, i, c, y, CH, nd))
        if not narrow:
            fails = sum(c["fail"] for c in row)
            skip = all(c["skip"] or (c["ok"] + c["fail"] == 0) for c in row)
            if skip:
                reason = d.get("skip_reason", {}).get(ck, "off")
                out.append(T("text", span("skip: ", "word") + span(reason, "val"), x="100%", dx="12", y=num(y + 11)))
            else:
                out.append(T("text", span(str(fails), "val") + span(" failed", "word"), x="100%", dx="12", y=num(y + 11)))
        y += RH
    grid_bottom = y
    # round trip time of the open check: p50 and p95 per day
    y0 = grid_bottom + 34 + (14 if narrow else 0)
    PH = 92
    vals = [v for v in d["p95"] if v is not None]
    top, step = nice_max(max(vals) * 1.02, 4)
    sy = lambda v: y0 + PH - v / top * PH
    tk = [i * step for i in range(int(round(top / step)) + 1)]
    for v in tk:
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        lab = f"{v * 1000:,.0f}"
        if narrow and v not in (0, tk[-1], tk[len(tk) // 2]):
            continue
        out.append(txt(num(-8), yy + 4, lab, "tick", "end"))
    out.append(T("text", span("rtt open", "val") + span(" in ms, p50 and p95 per day", "word"), x=-PL, y=num(y0 - (28 if narrow else 14)), cls="axt"))
    # gaps (no rounds) hatched
    i = 0
    while i < nd:
        if d["p50"][i] is None:
            j = i
            while j < nd and d["p50"][j] is None:
                j += 1
            out.append(span_rect(i / nd, j / nd, y0, PH, "hatchbox", (1, 1), hatch(uid)))
            if not narrow:
                out.append(plated(pc(i / nd), y0 + 18, "not recorded: before 2027-05-12", "note", None, dx=8))
            i = j
        i += 1

    def path(series):
        segs, cur = [], []
        for k, v in enumerate(series):
            if v is None:
                if cur:
                    segs.append(cur)
                cur = []
            else:
                cur.append((k + .5, (top - v) * 1000))
        if cur:
            segs.append(cur)
        return " ".join("M" + " L".join(f"{x:.2f} {yv:.1f}" for x, yv in s) for s in segs)
    vb = f"0 0 {nd} {top * 1000:.0f}"
    out.append(f'<svg x="0" y="{num(y0)}" width="100%" height="{PH}" viewBox="{vb}" preserveAspectRatio="none" overflow="visible">'
               f'<path d="{path(d["p95"])}" class="line l-p95"/><path d="{path(d["p50"])}" class="line l-p50"/></svg>')
    xl = pc((nd - .5) / nd)
    y95, y50 = sy(d["p95"][-1]), sy(d["p50"][-1])
    out.append(at(xl, y95, '<circle r="3" class="dot-p95"/>'))
    out.append(at(xl, y50, '<circle r="3.5" class="dot-p50"/>'))
    peak = max(range(nd), key=lambda k: d["p95"][k] or 0)
    out.append(txt(pc((peak + .5) / nd), sy(d["p95"][peak]) + 4, f"{d['p95'][peak] * 1000:,.0f} ms", "val halo", None, dx=8))
    if not narrow:
        a, b = y95 + 4, y50 + 4
        if b - a < 14:
            a = b - 14
        out.append(T("text", span("p95 ", "word") + span(f"{d['p95'][-1] * 1000:,.0f}", "val") + span(" ms", "word"), x="100%", dx="12", y=num(a)))
        out.append(T("text", span("p50 ", "word") + span(f"{d['p50'][-1] * 1000:,.0f}", "val") + span(" ms", "word"), x="100%", dx="12", y=num(b)))
    base = y0 + PH + .5
    every = 7 if not narrow else 14
    ticks = []
    for i, day in enumerate(days):
        if i % every == 0 or i == nd - 1:
            if 0 < nd - 1 - i < (5 if narrow else 3):
                continue
            ticks.append(((i + .5) / nd, day.strftime("%m-%d"), "end" if narrow and i == nd - 1 else "middle"))
    out.append(axis_time(ticks, base))
    out.append(T("text", esc("UTC days, 2027 · 06-03 until 09:14"), x=-PL, y=num(base + 34), cls="axt"))
    if narrow:
        out.append(T("text", span("p50 ", "word") + span(f"{d['p50'][-1] * 1000:,.0f}", "val") + span(" · p95 ", "word")
                     + span(f"{d['p95'][-1] * 1000:,.0f}", "val") + span(" ms on 06-03", "word"), x=-PL, y=num(y0 - 12), cls="axt"))
    return svg("".join(out), base + 40, (PL, PR), "ch-health" + (" n" if narrow else ""), f"Checks of {d['relay']}, 30 days", uid)


def health_key(uid):
    def sw(inner, defs=""):          # only the hatch swatch defines the pattern: every id in a page is unique
        return f'<svg class="ch ch-key" width="22" height="12" aria-hidden="true">{defs}{inner}</svg>'
    full = sw('<rect x="0" y="3" width="22" height="6" class="cell-full"/>')
    half = sw('<rect x=".5" y=".5" width="21" height="11" class="cell-half"/><rect x="0" y="6" width="22" height="6" class="cell-halffill"/>')
    ring = sw('<rect x=".75" y=".75" width="20.5" height="10.5" class="cell-ring"/>')
    dots = sw(f'<rect x="0" y="0" width="22" height="12" class="cell-dots" fill="{hatch(uid)}"/>', pattern(uid))
    return (f'<p class="chart-key"><span class="kp">{full} every round ok</span><span class="kp">{half} some rounds failed</span>'
            f'<span class="kp">{ring} every round failed</span>'
            f'<span class="kp">{dots} not looked at: <code>skip</code> or <code>unknown</code>, with the reason</span></p>')


def health_parts(d, uid):
    rows = []
    for ck in d["checks"]:
        row = d["cells"][ck]
        ok = sum(c["ok"] for c in row)
        fail = sum(c["fail"] for c in row)
        skip = sum(c["skip"] for c in row)
        unk = sum(c["unknown"] - c.get("noround", 0) for c in row)
        reasons = sorted({c["reason"] for c in row if c["reason"] and c["reason"] != "not recorded"})
        rows.append([ck, n(ok), n(fail), n(skip), n(unk), (", ".join(f"<code>{r}</code>" for r in reasons) or "–", "w")])
    days = []
    for i, day in enumerate(d["days"]):
        if d["p50"][i] is None:
            days.append([day.strftime("%Y-%m-%d"), ("not recorded", "w unk"), ("not recorded", "w unk")])
        else:
            days.append([day.strftime("%Y-%m-%d"), u(f"{d['p50'][i] * 1000:,.0f}", "ms"), u(f"{d['p95'][i] * 1000:,.0f}", "ms")])
    return {
        "key": health_key(uid),
        "table": table(["Check", "ok", "fail", "skip", "unknown", "Reasons"], rows, num_cols=(1, 2, 3, 4),
                       caption="Rounds per result, 2027-05-05 to 2027-06-03 09:14 UTC. The census did not run before 2027-05-12 14:20 UTC and on 2027-06-03 from 02:40 to 03:25 UTC (host restart): those rounds count as unknown.")
                 + table(["Day", "rtt open, p50", "rtt open, p95"], days, num_cols=(1, 2)),
    }


# =====================================================================================
# form 2: time series (lines; a gap is hatched, never a line to zero)
# =====================================================================================
def series(d, uid, narrow):
    t0, t1 = d["t0"], d["t1"]
    tot = (t1 - t0).total_seconds()
    fx = lambda ts: (ts - t0).total_seconds() / tot
    multi = len(d["series"]) > 1
    PL = 50 if not narrow else 44
    PR = (64 if multi else 0) if narrow else (124 if multi else 104)
    TOP, PH = 44, 150 if not narrow else 130
    vmax = max(v for _, pts in d["series"] for _, v in pts if v is not None)
    top, step = nice_max(vmax * 1.04, 5 if not narrow else 2)
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    tk = [i * step for i in range(int(round(top / step)) + 1)]
    for v in tk:
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(txt(num(-8), yy + 4, f"{v:,.0f}", "tick", "end"))
    for g0, g1, lab in d["gaps"]:
        a, b = fx(g0), fx(g1)
        out.append(span_rect(a, b, TOP, PH, "hatchbox", (0, 0), hatch(uid), f"{lab} · {g0:%H:%M}–{g1:%H:%M} UTC"))
        anchor = "end" if a > .6 else ("start" if a < .3 else "middle")
        xx = pc(b) if anchor == "end" else (pc(a) if anchor == "start" else pc((a + b) / 2))
        out.append(T("text", esc(lab if not narrow else "not recorded"), x=xx, y=num(TOP - 9), text_anchor=anchor, cls="note"))
        out.append(vline(pc((a + b) / 2), TOP - 4, TOP, "axis"))
    W = 1000

    def path(pts, area=False):
        segs, cur = [], []
        for ts, v in pts:
            if v is None:
                if cur:
                    segs.append(cur)
                cur = []
            else:
                cur.append((fx(ts) * W, (top - v)))
        if cur:
            segs.append(cur)
        if not area:
            return " ".join("M" + " L".join(f"{x:.1f} {y:.0f}" for x, y in s) for s in segs)
        return " ".join("M" + f"{s[0][0]:.1f} {top:.0f} L" + " L".join(f"{x:.1f} {y:.0f}" for x, y in s) + f" L{s[-1][0]:.1f} {top:.0f}Z" for s in segs)
    inner = []
    for name, pts in d["series"]:
        c = "ink" if name == "all" else name
        if not multi:
            inner.append(f'<path d="{path(pts, True)}" class="area c-{c}"/>')
        inner.append(f'<path d="{path(pts)}" class="line c-{c}"/>')
    out.append(f'<svg x="0" y="{TOP}" width="100%" height="{PH}" viewBox="0 0 {W} {top:.0f}" preserveAspectRatio="none" overflow="visible">{"".join(inner)}</svg>')
    # end labels
    # end labels: in the right column, one per series; the collision step keeps them a text height apart
    ends = [(name, pts[-1][1], fx(pts[-1][0])) for name, pts in d["series"]]
    ly = spread([sy(v) for _, v, _ in ends], 16, TOP, TOP + PH + 6)
    for (name, v, xf), yy in zip(ends, ly):
        c = "ink" if name == "all" else name
        out.append(at(pc(xf), sy(v), '<circle r="3.5" class="mk"/>', f"c-{c}", f"{name} · {v:,} {d['unit']}"))
        if narrow and not multi:       # one series on a phone: the label above the last point
            lab = span(f"{v:,}", "val") + span(" " + d["unit"], "word")
            out.append(T("text", lab, x="100%", y=num(sy(v) - 9), text_anchor="end", cls="halo"))
        elif narrow:                   # several series on a phone: a short column, the unit is in the title
            out.append(T("text", span(name + " ", "meth") + span(f"{v:,}", "val"), x="100%", dx="8", y=num(yy + 4)))
        else:
            lab = (span(name + " ", "meth") if multi else "") + span(f"{v:,}", "val") + span(" " + d["unit"], "word")
            out.append(T("text", lab, x="100%", dx="10", y=num(yy + 4)))
    # time axis
    base = TOP + PH + .5
    every = d["ticks_h"] * (2 if narrow else 1)
    ticks = []
    ts = t0.replace(minute=0, second=0, microsecond=0) + timedelta(hours=1)
    while ts <= t1:
        if ts.hour % every == 0:
            lab = ts.strftime("%H:%M") + (("\n" + ts.strftime("%m-%d")) if ts.hour == 0 else "")
            ticks.append((fx(ts), lab, "middle"))
        ts += timedelta(hours=1)
    out.append(axis_time(ticks, base))
    two = any("\n" in lab for _, lab, _ in ticks)
    out.append(T("text", esc(d["what"] if not narrow else "per second, 5 min average"), x=-PL, y=num(14), cls="axt"))
    out.append(T("text", esc(f"UTC, {t0:%Y-%m-%d %H:%M} to {t1:%Y-%m-%d %H:%M}"), x=-PL, y=num(base + (46 if two else 34)), cls="axt"))
    return svg("".join(out), base + (52 if two else 40), (PL, PR), "ch-series" + (" n" if narrow else ""), d["what"], uid)


def series_parts(d):
    rows = []
    names = [nm for nm, _ in d["series"]]
    pts = {nm: dict(p) for nm, p in d["series"]}
    times = [ts for ts, _ in d["series"][0][1]]
    for i, ts in enumerate(times):
        if ts.minute != 10 and i != len(times) - 1:
            continue
        cells = [ts.strftime("%Y-%m-%d %H:%M")]
        for nm in names:
            v = pts[nm][ts]
            cells.append(("not recorded", "w unk") if v is None else n(v))
        rows.append(cells)
    for g0, g1, lab in d["gaps"]:
        rows.append([f"{g0:%Y-%m-%d %H:%M}–{g1:%H:%M}"] + [("not recorded", "w unk")] * len(names))
    head = ["Time (UTC)"] + [("all methods" if nm == "all" else nm) + ' <span class="unit">per s</span>' for nm in names]
    return {"table": table(head, rows, num_cols=tuple(range(1, len(names) + 1)),
                           caption="One 5 min average per hour (the chart draws all 288); the last row is the latest value; gaps at the end.")}


# =====================================================================================
# columns: events per insert day
# =====================================================================================
def columns(d, uid, narrow):
    days, vals = d["days"], d["values"]
    nd = len(days)
    PL = 44 if not narrow else 40
    PR = 0 if narrow else 112
    TOP, PH = 32, 150 if not narrow else 120
    top, step = nice_max(max(vals) * 1.04, 3)
    sy = lambda v: TOP + PH - v / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(sy(v)) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(txt(num(-8), yy + 4, "0" if v == 0 else f"{v / 1e6:,.0f} M", "tick", "end"))
    for i, (day, v) in enumerate(zip(days, vals)):
        partial = i in (0, nd - 1)
        c = (i + .5) / nd
        half = "min(calc(%s - 1.5px), 9px)" % pc(.5 / nd)
        st = f"x:calc({pc(c)} - {half});width:calc(2 * {half})"
        tip = f"{day:%Y-%m-%d} · {v:,} events" + (f" · {d['partial_first']}" if i == 0 else (f" · {d['partial_last']}" if i == nd - 1 else ""))
        h_ = v / top * PH
        if partial:
            out.append(T("rect", title(tip), style=st, y=num(sy(v) + .5), height=num(h_ - .5), cls="bar-part"))
        else:
            out.append(T("rect", title(tip), style=st, y=num(sy(v)), height=num(h_), cls="bar"))
    last = vals[-1]
    lab = span(f"{last:,}", "val") + span(" so far", "word")
    if narrow:
        out.append(T("text", lab, x="100%", y=num(TOP - 6), text_anchor="end"))
    else:
        out.append(T("text", lab, x="100%", dx="10", y=num(sy(last) + 4)))
        out.append(T("text", esc(d["partial_last"]), x="100%", dx="10", y=num(sy(last) + 18), cls="note"))
    base = TOP + PH + .5
    ticks = [((i + .5) / nd, day.strftime("%m-%d"), "middle") for i, day in enumerate(days) if (day.day - 12) % (7 if not narrow else 14) == 0]
    out.append(axis_time(ticks, base))
    out.append(T("text", esc("insert day (UTC), 2027 · outlined: a part of a day"), x=-PL, y=num(base + 34), cls="axt"))
    if not narrow:
        out.append(T("text", esc("events per insert day"), x=-PL, y=num(TOP - 16), cls="axt"))
    return svg("".join(out), base + 40, (PL, PR), "ch-cols" + (" n" if narrow else ""), "Events per insert day", uid)


def columns_parts(d):
    rows = []
    for i, (day, v) in enumerate(zip(d["days"], d["values"])):
        note = d["partial_first"] if i == 0 else (d["partial_last"] if i == len(d["days"]) - 1 else "")
        rows.append([day.strftime("%Y-%m-%d"), n(v), (note, "w muted")])
    return {"table": table(["Insert day", "Events", "Note"], rows, num_cols=(1,))}


# =====================================================================================
# form 3: coverage bands (where "absent" can be claimed)
# =====================================================================================
OUTCOME_LENS = {"ok": None, "open": "half-muted", "interrupted": "half", "saturated": "half", "rate_limited": "half",
                "refused_auth": "ring", "refused_size": "ring", "refused_age": "ring", "violation": "ring", "stopped": "ring-muted"}
COVERS = {"ok", "open", "interrupted", "saturated", "rate_limited"}     # a band with these outcomes covered its time


def seg_parts(seg):
    """(method, from, to, outcome, words): words name the band ("live", "neg window", "req windows")."""
    meth, a, b, outcome = seg[:4]
    words = seg[4] if len(seg) > 4 else ("live" if meth == "live" else f"{meth} window")
    return meth, a, b, outcome, words


def covering(seg):
    meth, a, b, outcome, _ = seg_parts(seg)
    return outcome in COVERS and not (meth != "live" and outcome == "open")   # a history session still running proves nothing yet


def union_gaps(segs, t0, t1):
    """The times no session covered, between t0 and t1: [(from, to)]."""
    spans = sorted((seg_parts(s)[1], seg_parts(s)[2]) for s in segs if covering(s))
    gaps, cur = [], t0
    for a, b in spans:
        if a > cur:
            gaps.append((cur, a))
        cur = max(cur, b)
    if cur < t1:
        gaps.append((cur, t1))
    return gaps


def cov_ticks(t0, t1, narrow):
    tot = (t1 - t0).total_seconds()
    out = []
    if tot <= 36 * 3600:
        step = 3 if not narrow or tot <= 12 * 3600 else 6
        ts = t0.replace(minute=0, second=0, microsecond=0) + timedelta(hours=1)
        while ts <= t1:
            if ts.hour % step == 0:
                out.append((ts, ts.strftime("%H:%M")))
            ts += timedelta(hours=1)
    else:
        ts = t0.replace(hour=0, minute=0, second=0, microsecond=0) + timedelta(days=1)
        k = 0
        while ts <= t1:
            if not narrow or k % 2 == 0:
                out.append((ts, ts.strftime("%m-%d")))
            ts += timedelta(days=1)
            k += 1
    return out


def coverage(d, uid, narrow):
    t0, t1, ev = d["t0"], d["t1"], d.get("event")
    tot = (t1 - t0).total_seconds()
    fx = lambda ts: (ts - t0).total_seconds() / tot
    rows = d["rows"]
    seen_relays = set(d.get("seen", [r[0] for r in D.ARRIVAL_EVENT["rows"] if r[1] == "seen"]))
    short_gap, mw = d.get("short_gap", timedelta(hours=1)), d.get("min_gap_px", 3)
    out = []
    if not narrow:
        labels = [cut(r[0], 26) for r in rows]
        PL = int(max(text_w(s, 13) for s in labels)) + 20
        PR = 104 if ev else 16
        RH, TOP, BH = 30, 22, 10
    else:
        labels = [cut(r[0], 34) for r in rows]
        PL, PR, RH, TOP, BH = 0, 0, 40, 40, 10
    y = TOP
    for (relay, segs), lab in zip(rows, labels):
        yb = y + (RH - BH) / 2 if not narrow else y + 20
        out.append(T("text", title(relay) + esc(lab), x="0" if narrow else -PL, y=num(y + 12 if narrow else yb + 9), cls="lab"))
        short = []
        for a, b in union_gaps(segs, t0, t1):
            tip = f"{relay} · no session · {utc(a)} to {utc(b)}"
            if is_short(a, b, d):
                short.append((fx(a), fx(b), tip))
            else:
                out.append(span_rect(fx(a), fx(b), yb, BH, "hatchbox", (0, 0), hatch(uid), tip))
        lenses, prev = [], None
        # live bands first, history windows on top: a window is a span of created_at, not the time the session ran
        for seg in sorted(segs, key=lambda s: (s[0] != "live", s[1])):
            meth, a, b, outcome, words = seg_parts(seg)
            fa, fb = fx(max(a, t0)), fx(min(b, t1))
            kind = "open time" if meth == "live" else ("windows" if words.endswith("windows") else "window")
            tip = f"{relay} · {meth} · {kind} {utc(a)} to {utc(b)} · {outcome}"
            if covering(seg):
                out.append(span_rect(fa, fb, yb, BH, f"band c-{meth}", (0, 0), None, tip))
            else:                                   # refused or still running: it covers nothing, so the hatch stays
                out.append(span_rect(fa, fb, yb + .75, BH - 1.5, f"band-out c-{meth}", (.75, .75), None, tip))
            if words != prev and fb - fa > 0.12 and not narrow:
                out.append(txt(pc(fa), yb - 3, words, "meth sm", None, dx=2))
            prev = words
            ln = OUTCOME_LENS.get(outcome)
            if ln:     # on the band, inside its end: it never covers the gap after it or a label above the band
                cls = {"half": "st-part", "ring": "st-none", "half-muted": "st-unknown", "ring-muted": "st-unknown"}[ln]
                lenses.append(at(pc(fb), yb + BH / 2, lens(ln.split("-")[0], 3.6), cls, f"{relay} · session {outcome} · {utc(b)}", dx=-5))
        for f0, f1, tip in short:  # a short gap is drawn at least mw px wide, centred on its time
            mid, half = pc((f0 + f1) / 2), pc((f1 - f0) / 2)
            st = f"x:calc({mid} - max({num(mw / 2)}px, {half}));width:max({mw}px, calc(2 * {half}))"
            out.append(T("rect", "", style=st, y=num(yb), height=num(BH), cls="plate"))
            out.append(T("rect", title(tip), style=st, y=num(yb), height=num(BH), cls="hatchbox", fill=hatch(uid)))
        out.extend(lenses)
        if ev:
            # seen: the relay had the event. not_seen: a req or neg window that ended ok covers created_at.
            # A live session proves arrival, not absence. Anything else: unknown (no_session).
            cov = "unknown"
            if relay in seen_relays:
                cov = "seen"
            elif any(seg_parts(s)[1] <= ev <= seg_parts(s)[2] and seg_parts(s)[3] == "ok" and s[0] in ("req", "neg") for s in segs):
                cov = "not_seen"
            word, form, cls = {"seen": ("seen", "full", "st-ok"), "not_seen": ("not_seen", "ring", "st-none"),
                               "unknown": ("unknown", "dots", "st-unknown")}[cov]
            if cov == "not_seen" and not narrow:   # name the window that proves it: it is too short to see here
                proof = next(seg_parts(s) for s in segs if seg_parts(s)[1] <= ev <= seg_parts(s)[2] and s[3] == "ok" and s[0] in ("req", "neg"))
                out.append(txt(pc(fx(ev)), yb - 3, f"{proof[0]} window {proof[1]:%H:%M} to {proof[2]:%H:%M}, ended ok", "meth sm halo", "end", dx=-12))
            if narrow:
                out.append(T("text", esc(word), x="100%", dx="-6", y=num(y + 12), text_anchor="end", cls="meth halo"))
            else:
                out.append(at("100%", yb + 5, lens(form, 4.2), cls, None, dx=16))
                out.append(T("text", esc(word), x="100%", dx="26", y=num(yb + 9), cls="meth"))
        y += RH
    if ev:
        e = fx(ev)
        out.append(vline(pc(e), TOP - 6, y, "sel"))
        out.append(txt(pc(e), TOP - 10, "this event", "note sel-t", "end", dx=-4))
    base = y + 4.5
    ticks = []
    for ts, lab in cov_ticks(t0, t1, narrow):
        ticks.append((fx(ts), lab, "middle"))
        out.insert(0, vline(pc(fx(ts)), TOP - 2, base, "grid"))
    out.append(hline(base, "0", "100%", "axis"))
    out.append(axis_time(ticks, base))
    words = (f"created_at, UTC, {t0:%Y} · a live band is the time a live session was open · a req or neg band is the created_at window "
             "that history sessions asked for (each ran for seconds or minutes) · hatched: no session covered it")
    t, k = lines(str(-PL) if not narrow else "0", base + 34, words if not narrow else
                 f"created_at, UTC, {t0:%Y} · live: open time · req, neg: window asked for · hatched: no session", "axt", 150 if not narrow else 54)
    out.append(t)
    if ev and not narrow:
        out.append(T("text", esc(f"at {ev:%H:%M:%S} UTC"), x="100%", dx="10", y=num(TOP - 10), cls="axt"))
    elif narrow:
        kx = 0
        for meth in ("live", "req", "neg"):
            out.append(T("rect", "", x=str(kx), y="6", width="14", height="8", cls=f"band c-{meth}"))
            out.append(T("text", esc(meth), x=str(kx + 18), y="14", cls="meth"))
            kx += 64
    return svg("".join(out), base + 40 + (k - 1) * 14, (PL, PR), "ch-cov" + (" n" if narrow else ""), "Coverage of relays by session", uid)


def is_short(a, b, d):
    """A gap shorter than short_gap (1 h) and under 1 % of the axis: it could be under 2 px, so it gets a minimum width."""
    return b - a < d.get("short_gap", timedelta(hours=1)) and (b - a) / (d["t1"] - d["t0"]) < 0.01


def short_gaps(d):
    """The gaps shorter than d["short_gap"], each named once: [(from, to, [relays])]."""
    found = {}
    for relay, segs in d["rows"]:
        for a, b in union_gaps(segs, d["t0"], d["t1"]):
            if a > d["t0"] and b < d["t1"] and is_short(a, b, d):
                found.setdefault((a, b), []).append(relay)
    return [(a, b, r) for (a, b), r in sorted(found.items())]


def coverage_parts(d):
    rows = []
    for relay, segs in d["rows"]:
        for seg in segs:
            meth, a, b, outcome, words = seg_parts(seg)
            kind = "open time" if meth == "live" else ("windows" if words.endswith("windows") else "window")
            rows.append([esc(cut(relay, 34)), meth, kind, utc(a), utc(b), outcome])
    named = []
    for a, b, relays in short_gaps(d):
        # a relay whose sessions all ended before the gap has no session there either
        every = len(relays) == sum(1 for _, sg in d["rows"] if max(seg_parts(x)[2] for x in sg) >= a)
        who = "all relays" if every and len(d["rows"]) > 1 else ", ".join(relays)
        why = " (host restart)" if every and len(d["rows"]) > 1 else ""
        named.append(f"{a:%m-%d %H:%M} to {b:%H:%M} UTC, {who}{why}")
    cap = d.get("caption", "")
    if named:
        cap = (cap + " " if cap else "") + (f"Gaps shorter than 1 h are drawn at least {d.get('min_gap_px', 3)} px wide, so they show at "
                                            "this scale: " + "; ".join(named) + ".")
    return {"caption": cap, "table": table(["Relay", "Method", "Band", "From", "To", "Outcome"], rows,
                           caption=f"Sessions from {utc(d['t0'])} to {utc(d['t1'])}, by created_at. A live band is the time the live session "
                                   "was open; it proves arrival, not absence. A req or neg band is the created_at window that history "
                                   "sessions asked for. not_seen needs such a window that ended ok over created_at; a time with no "
                                   "such session is unknown (no_session).")}


# =====================================================================================
# form 5: distributions
# =====================================================================================
def apportion(total, shares):
    """Whole counts from shares that add up to total exactly (largest remainder)."""
    raw = [total * s for s in shares]
    out = [math.floor(r) for r in raw]
    for k in sorted(range(len(raw)), key=lambda k: raw[k] - out[k], reverse=True)[:total - sum(out)]:
        out[k] += 1
    return out


def hist(d, uid, narrow):
    bins, share = d["bins"], d["share"]
    nb = len(bins)
    PL, PR = (44, 8) if not narrow else (36, 0)
    TOP, PH = 32, 150 if not narrow else 120
    top, step = nice_max(max(share) * 100 * 1.08, 4 if not narrow else 2)
    sy = lambda v: TOP + PH - v * 100 / top * PH
    out = []
    for i in range(int(round(top / step)) + 1):
        v = i * step
        yy = math.floor(TOP + PH - v / top * PH) + .5
        out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
        out.append(txt(num(-8), yy + 4, f"{v:g}" + (" %" if i == int(round(top / step)) else ""), "tick", "end"))
    for i, (b, s) in enumerate(zip(bins, share)):
        c = (i + .5) / nb
        half = "min(calc(%s - 2px), 12px)" % pc(.5 / nb)
        st = f"x:calc({pc(c)} - {half});width:calc(2 * {half})"
        cnt = apportion(d["total"], share)[i]
        out.append(T("rect", title(f"{b} relays · {cnt:,} events · {s * 100:.1f} %"), style=st, y=num(sy(s)), height=num(TOP + PH - sy(s)), cls="bar"))
        lab = f"{s * 100:.1f}"           # a share has one decimal
        out.append(txt(pc(c), sy(s) - 5, lab, "val sm", "middle"))
        out.append(txt(pc(c), TOP + PH + 16, b, "tick", "middle"))
    base = TOP + PH
    out.append(T("text", esc("relays that hold the event (bins double in width)"), x=-PL, y=num(base + 34), cls="axt"))
    out.append(T("text", esc("share of events, %"), x=-PL, y=num(TOP - 18), cls="axt"))
    return svg("".join(out), base + 40, (PL, PR), "ch-hist" + (" n" if narrow else ""), "Events by number of relays", uid)


def hist_parts(d):
    rows, cum = [], 0
    counts = apportion(d["total"], d["share"])
    assert sum(counts) == d["total"]
    for b, s, c in zip(d["bins"], d["share"], counts):
        cum += s
        rows.append([b, n(c), f"{s * 100:.1f}", f"{cum * 100:.1f}"])
    return {"table": table(["Relays", "Events", "Share, %", "Cumulative, %"], rows, num_cols=(1, 2, 3),
                           caption=f"{n(d['total'])} events stored, insert days 2027-05-12 to 2027-06-03. Median {d['median']}, mean {d['mean']}. Aliases merged.")}


def pct(vals, p):
    k = (len(vals) - 1) * p
    lo = math.floor(k)
    hi = min(lo + 1, len(vals) - 1)
    return vals[lo] + (vals[hi] - vals[lo]) * (k - lo)


def rtt(d, uid, narrow):
    lo, hi = -2, 1                 # 10 ms .. 10 s
    per = 6 if not narrow else 4
    nbin = (hi - lo) * per
    fx = lambda s: (math.log10(s) - lo) / (hi - lo)
    PL, PR = (64, 8) if not narrow else (0, 0)
    PH = 64
    LR = 13                        # one row of percentile labels: p50 lowest, p95 over it, p99 at the top
    GAPY = 44 + 2 * LR if not narrow else 56 + 2 * LR
    out = []
    y = 34 + 2 * LR if not narrow else 36 + 2 * LR
    shares = {}
    for net in ("clearnet", "tor"):
        vals = d[net]
        cnt = [0] * nbin
        for v in vals:
            k = int((math.log10(v) - lo) * per)
            cnt[min(max(k, 0), nbin - 1)] += 1
        shares[net] = [c / len(vals) for c in cnt]
    top, step = nice_max(max(max(s) for s in shares.values()) * 100, 2)
    for net in ("clearnet", "tor"):
        vals = d[net]
        sh = shares[net]
        if narrow:
            out.append(T("text", span(net, "val") + span(f"  {len(vals):,} relays", "word"), x="0", y=num(y - 22 - 2 * LR)))
        else:
            out.append(T("text", esc(net), x=-PL, y=num(y + 12), cls="lab"))
            out.append(T("text", span(f"{len(vals):,}", "val") + span(" relays", "word"), x=-PL, y=num(y + 27), cls="sm"))
        for v in (0, top):
            yy = math.floor(y + PH - v / top * PH) + .5
            out.append(hline(yy, "0", "100%", "axis" if v == 0 else "grid"))
            if not narrow and v:
                out.append(txt("100%", yy + 4, f"{v:g} %", "tick", "end", dx=None))
        for k, s in enumerate(sh):
            if not s:
                continue
            f0, f1 = k / nbin, (k + 1) / nbin
            hh = s * 100 / top * PH
            out.append(span_rect(f0, f1, y + PH - hh, hh, f"bar c-{net}", (1, 1), None,
                                 f"{net} · {10 ** (lo + k / per) * 1000:,.0f}–{10 ** (lo + (k + 1) / per) * 1000:,.0f} ms · {s * 100:.1f} % of relays"))
        # percentile labels stacked in rows, each beside the top of its own hairline and to its left: a label
        # can only cross the hairlines of lower percentiles, and those stop in the rows under it, so none collide
        for j, (p, lab) in enumerate(((.5, "p50"), (.95, "p95"), (.99, "p99"))):
            v = pct(vals, p)
            x = pc(fx(v))
            yl = y - 6 - j * LR
            out.append(vline(x, yl - 9, y + PH, "pct"))
            vv, unit = ms_unit(v)
            left = fx(v) < 0.3
            out.append(T("text", span(lab + " ", "word") + span(vv, "val") + span(" " + unit, "word"), x=x, y=num(yl),
                         dx="4" if left else "-4", text_anchor=None if left else "end", cls="halo"))
        y += PH + GAPY
    base = y - GAPY + .5
    ticks = [(fx(10 ** e), lab if not narrow else lab[:-3], "middle")      # on a phone the unit is in the axis title
             for e, lab in ((-2, "10 ms"), (-1, "100 ms"), (0, "1,000 ms"), (1, "10,000 ms"))]
    ticks[0] = (ticks[0][0], ticks[0][1], "start")
    ticks[-1] = (ticks[-1][0], ticks[-1][1], "end")
    for e in range(lo, hi):
        for k in range(2, 10):
            out.append(vline(pc(fx(k * 10 ** e)), base, base + 3, "axis minor"))
    out.append(axis_time(ticks, base))
    t, k = lines(str(-PL) if not narrow else "0", base + 34, ("median rtt open per relay, last 24 h, log scale" if not narrow else
                 "median rtt open per relay in ms, last 24 h, log scale") + " · bars: share of the relays of the network",
                 "axt", 200 if not narrow else 52)
    out.append(t)
    return svg("".join(out), base + 40 + (k - 1) * 14, (PL, PR), "ch-rtt" + (" n" if narrow else ""), "Round trip time across relays", uid)


def rtt_parts(d):
    rows = []
    for net in ("clearnet", "tor"):
        v = d[net]
        rows.append([net, n(len(v))] + [u(*ms_unit(pct(v, p))) for p in (.5, .95, .99)] + [u(*ms_unit(v[-1]))])
    return {"table": table(["Network", "Relays", "p50", "p95", "p99", "max"], rows, num_cols=(1, 2, 3, 4, 5),
                           caption="Active relays with at least one ok open check in the last 24 h.")}


# =====================================================================================
# form 6: overlap of the top relays (an HTML table with the ramp)
# =====================================================================================
def overlap_html(d):
    rel = d["relays"]
    head = "".join(f'<th class="num" scope="col"><span class="d">{i + 1}</span></th>' for i in range(len(rel)))
    body = []
    for r, name in enumerate(rel):
        cells = []
        for c in range(len(rel)):
            s = d["share"][r][c]
            if s is None:
                cells.append('<td class="diag"><span class="muted">–</span></td>')
                continue
            q = min(int(s * 5), 4) + 1
            cells.append(f'<td class="q q{q}" title="{esc(name)}: {s * 100:.1f} % of its events are also on {esc(rel[c])}">{s * 100:.1f}</td>')
        body.append(f'<tr><th scope="row"><span class="d muted">{r + 1}</span> <span class="d">{esc(name)}</span></th>{"".join(cells)}'
                    f'<td class="num ev">{n(d["sightings"][r])}</td></tr>')
    scale = "".join(f'<span class="q q{i}">{lo} to {lo + 19.9 if lo < 80 else 100:g}</span>' for i, lo in zip(range(1, 6), range(0, 100, 20)))
    return (f'<div class="scroll-x"><table class="ch-matrix"><thead><tr><th>Of the events of this relay …</th>{head}'
            f'<th class="num ev">Sightings, {esc(d["window"])}</th></tr></thead><tbody>{"".join(body)}</tbody></table></div>'
            f'<p class="chart-key ramp-key"><span>… the share, in %, also seen on relay 1 to 6, {esc(d["window"])}:</span> {scale}</p>')


# =====================================================================================
# small forms
# =====================================================================================
def meter_html(d, uid):
    seen, ns, unk = d["seen"], d["not_seen"], d["unknown"]
    tot = seen + ns + unk
    f1 = max(seen / tot, 0.004)
    f2 = f1 + ns / tot
    why = ", ".join(f"{k} {n(v)}" for k, v in d.get("reasons", {}).items())
    body = (span_rect(0, f1, 0, 12, "cell-full", (0, 1), None, f"seen {seen:,}")
            + span_rect(f1, f2, .75, 10.5, "cell-ring", (1.75, 1.75), None, f"not_seen {ns:,}")
            + span_rect(f2, 1, 0, 12, "cell-dots", (1, 0), hatch(uid), f"unknown {unk:,}" + (f" · {why}" if why else "")))
    s = svg(body, 12, (0, 0), "ch-meter", f"Coverage over {tot:,} collected relays", uid)

    def item(form, word, v, extra=""):
        return (f'<span class="kp">{state_html(form, word)} <span class="d">{n(v)}</span> '
                f'<span class="unit">({v / tot * 100:.1f} %{extra})</span></span>')
    reasons = "".join(f'<span class="kp"><code>{esc(k)}</code> <span class="d">{n(v)}</span></span>' for k, v in d.get("reasons", {}).items())
    legend = (f'<p class="chart-key meter-key">{item("full", "seen", seen)}{item("ring", "not_seen", ns)}'
              f'{item("dots", "unknown", unk)}</p>'
              + (f'<p class="chart-key meter-key"><span class="unit">unknown, by reason:</span> {reasons}</p>' if reasons else ""))
    return s + legend


def spark(vals, uid):
    W, H = 112, 22
    nv = len(vals)
    known = [v for v in vals if v is not None]
    top = max(known) * 1.1
    xs = lambda i: 2 + i * (W - 6) / (nv - 1)
    ys = lambda v: H - 2 - v / top * (H - 5)
    out = [f'<line x1="0" x2="{W}" y1="{H - 1.5}" y2="{H - 1.5}" class="axis"/>']
    segs, cur = [], []
    for i, v in enumerate(vals):
        if v is None:
            if cur:
                segs.append(cur)
            cur = []
        else:
            cur.append((xs(i), ys(v)))
    if cur:
        segs.append(cur)
    for s in segs:
        out.append('<path d="M' + " L".join(f"{x:.1f} {y:.1f}" for x, y in s) + '" class="line c-ink"/>')
    i = 0
    while i < nv:
        if vals[i] is None:
            j = i
            while j < nv and vals[j] is None:
                j += 1
            x0 = xs(i - .5) if i else 0
            out.append(f'<rect x="{x0:.1f}" y="1" width="{(xs(j - .5) if j < nv else W) - x0:.1f}" height="{H - 2.5}" class="hatchbox" fill="{hatch(uid)}"/>')
            i = j
        i += 1
    last = next((k for k in range(nv - 1, -1, -1) if vals[k] is not None))
    if last == nv - 1:
        out.append(f'<circle cx="{xs(last):.1f}" cy="{ys(vals[last]):.1f}" r="2.5" class="mk c-ink"/>')
    return f'<svg class="ch ch-spark" width="{W}" height="{H}" viewBox="0 0 {W} {H}" aria-hidden="true">{pattern(uid)}{"".join(out)}</svg>'


def sparks_html(rows, uid):
    """The relays list with a sparkline: sorted by sightings_24h; a relay with no session in the window sorts last
    and reads "no session", never 0."""
    body = []
    rows = sorted(rows, key=lambda r: (r[4] is None, -(r[4] or 0)))
    for k, (relay, state, method, vals, last) in enumerate(rows):
        form = {"active": "full", "flaky": "half", "down": "ring"}[state]
        lastc = ('<td class="num"><span class="unk">no session</span></td>' if last is None
                 else f'<td class="num">{n(last)}</td>')
        body.append(f'<tr><td>{esc(relay)}</td><td class="w">{state_html(form, state)}</td><td>{esc(method)}</td>'
                    f'<td class="spark">{spark(vals, f"{uid}-{k}")}</td>{lastc}</tr>')
    return ('<div class="scroll-x"><table class="tbl ch-sparks"><thead><tr><th>Relay</th><th>State</th><th>History</th>'
            '<th>Sightings per day, 05-20 to 06-02</th><th class="num">24 h</th></tr></thead><tbody>'
            + "".join(body) + "</tbody></table></div>")


def state_fig(d, uid):
    k = d["kind"]
    H = 120
    if k == "error":
        return ('<div class="notice err ch-state">' + signs.use("mark-err", "mark err") + '<span class="sr">Error: </span><div><p><b>The engine does not answer.</b> '
                'ClickHouse at <code>http://clickhouse:8123</code> refused the connection at 09:14:03 UTC.</p>'
                '<p>Nothing is drawn: an empty chart would read as zero. Ways forward: <code>bigbrotr doctor</code></p></div></div>')
    out = [hline(H - 24.5, "0", "100%", "axis"), txt("-8", H - 20.5, "0", "tick", "end")]
    for i, lab in enumerate(("06-01", "06-02", "06-03")):
        out.append(txt(pc(i / 2), H - 8, lab, "tick", "start" if i == 0 else ("end" if i == 2 else "middle")))
    if k == "empty":
        out.append('<svg x="0" y="%d" width="100%%" height="4" viewBox="0 0 10 4" preserveAspectRatio="none" overflow="visible"><path d="M0 2 L10 2" class="line c-ink"/></svg>' % (H - 27))
        out.append(at("100%", H - 25, '<circle r="3.5" class="mk"/>', "c-ink"))
        out.append(txt("50%", 34, "No sightings in this period.", "msg", "middle"))
        out.append(txt("50%", 52, "Sessions covered all of it: this is a measured 0.", "note", "middle"))
    else:
        out.append(f'<rect x="0" y="8" width="100%" height="{H - 33}" class="hatchbox" fill="{hatch(uid)}"/>')
        out.append('<rect style="x:calc(50% - 118px);width:236px" y="24" height="42" class="plate"/>')
        out.append(txt("50%", 41, "Not recorded.", "msg", "middle"))
        out.append(txt("50%", 58, "No session covers 06-01 08:20 to now.", "note", "middle"))
    return svg("".join(out), H, (28, 0), "ch-state", "Chart state", uid)


def rounds(d, uid, narrow):
    checks = d["checks"]
    nr = len(d["cells"][checks[0]])
    PL = 52
    RH, CH = 18, 13
    out = []
    y = 4
    for ck in checks:
        out.append(T("text", esc(ck), x=-PL, y=num(y + 10.5), cls="lab sm"))
        for i, res in enumerate(d["cells"][ck]):
            if res is None:
                continue
            f0, f1 = i / nr, (i + 1) / nr
            tm = d["day"] + timedelta(minutes=d["h0"] * 60 + i * d["step"])
            tip = f"{ck} · {tm:%Y-%m-%d %H:%M} UTC · {res}" + {"unknown": " · local_network", "fail": " · timeout", "skip": " · not_reached"}.get(res, "")
            hourly = ck in ("nip11", "dns", "tls")
            if hourly:
                f1 = f0 + 1 / nr
            if res == "ok":
                out.append(span_rect(f0, f1, y + OKPAD, CH - 2 * OKPAD, "cell-full", (.5, .5), None, tip))
            elif res == "fail":
                out.append(span_rect(f0, f1, y + .75, CH - 1.5, "cell-ring", (1.25, 1.25), None, tip))
            else:
                out.append(span_rect(f0, f1, y, CH, "cell-dots", (.5, .5), hatch(uid), tip))
        y += RH
    base = y + 2.5
    out.append(hline(base, "0", "100%", "axis"))
    ticks = []
    for h in range(d["h0"], d["h1"] + 1):
        f = (h - d["h0"]) / (d["h1"] - d["h0"])
        if narrow and h % 2:
            continue
        ticks.append((f, f"{h:02d}:00", "start" if f == 0 else ("end" if f == 1 else "middle")))
    out.append(axis_time(ticks, base))
    t, k = lines(str(-PL), base + 34, f"{d['day']:%Y-%m-%d}, UTC · one cell per round (5 min); nip11, dns and tls run once an hour",
                 "axt", 200 if not narrow else 56)
    out.append(t)
    return svg("".join(out), base + 40 + (k - 1) * 14, (PL, 0), "ch-rounds", "Rounds of the census", uid)


# --------------------------------------------------------------------- the drawn mistakes
def mini_gap(d, uid, narrow):
    pts = d["pts"]
    nv = len(pts)
    H, TOP, PH = 120, 12, 80
    top = 240
    out = [hline(TOP + PH + .5, "0", "100%", "axis"), txt("-6", TOP + PH + 4, "0", "tick", "end"), txt("-6", TOP + 4, "240", "tick", "end")]
    out.append(hline(TOP + .5, "0", "100%", "grid"))
    if d["wrong"]:
        p = "M" + " L".join(f"{i * 10:.0f} {top - (v or 0):.0f}" for i, v in pts)
    else:
        segs, cur = [], []
        for i, v in pts:
            if v is None:
                segs.append(cur) if cur else None
                cur = []
            else:
                cur.append((i * 10, top - v))
        segs.append(cur)
        p = " ".join("M" + " L".join(f"{x:.0f} {y:.0f}" for x, y in s) for s in segs if s)
        a, b = 20 / (nv - 1), 28 / (nv - 1)
        out.append(span_rect(a, b, TOP, PH, "hatchbox", (0, 0), hatch(uid)))
        out.append(plated(pc((a + b) / 2), TOP + 30, "not recorded", "note", "middle"))
    out.append(f'<svg x="0" y="{TOP}" width="100%" height="{PH}" viewBox="0 0 {(nv - 1) * 10} {top}" preserveAspectRatio="none" overflow="visible"><path d="{p}" class="line c-ink"/></svg>')
    if d["wrong"]:
        out.append(txt(pc(24 / (nv - 1)), TOP + PH - 6, "reads as a measured 0", "note halo", "middle"))
    return svg("".join(out), H - 12, (30, 0), "ch-mini", "Gap", uid)


def mini_arrival(d, uid, narrow):
    rows = [r for r in d["ev"]["rows"] if r[1] == "seen"]
    if d["wrong"]:
        f = lambda s: s / 120
        ticks = [(0, "0", "start"), (.25, "30 s", "middle"), (.5, "1 min", "middle"), (.75, "1 min 30 s", "middle"), (1, "2 min", "end")]
    else:
        f, tk, _ = arrival_scale(d["ev"]["rows"])
        ticks = [(f(s), lab, "start" if s == 0 else ("end" if lab == "2 min" else "middle")) for s, lab in tk if lab not in ("0.1 s", "1 min")]
    out = []
    RH = 14
    for i, (relay, cov, method, off, note) in enumerate(rows):
        yl = 6 + i * RH + .5
        out.append(hline(yl, "0", "100%", "track"))
        out.append(at(pc(f(off)), yl, SHAPE[method].replace('r="5"', 'r="4"'), f"c-{method}", f"{relay} · {offset(off)}"))
    base = 6 + len(rows) * RH + .5
    out.append(hline(base, "0", "100%", "axis"))
    out.append(axis_time(ticks, base))
    return svg("".join(out), base + 22, (8, 8), "ch-mini", "Arrival, scale", uid)


def mini_cells(d, uid, narrow):
    h = d["health"]
    out = []
    y = 2
    for ck in ("open", "read", "write_stored"):
        out.append(T("text", esc(ck), x="-84", y=num(y + 10.5), cls="lab sm"))
        for i, c in enumerate(h["cells"][ck][10:28]):
            f0, f1 = i / 18, (i + 1) / 18
            form = day_form(c)
            if d["wrong"]:
                cls = {"full": "w-ok", "half": "w-err", "ring": "w-err", "dots": "w-unk", "skip": "w-unk"}[form]
                out.append(span_rect(f0, f1, y, 13, cls, (1, 1)))
            else:
                hc = dict(c)
                out.append(health_cells({"days": h["days"][10:28]}, uid, i, hc, y, 13, 18))
        y += 18
    return svg("".join(out), y + 2, (84, 0), "ch-mini", "Day cells", uid)


# =====================================================================================
# palette exhibits (they hold measured values: wrapped as palette-data)
# =====================================================================================
def palette_swatches(m):
    out = []
    for name in ("light", "dark"):
        t = m[name]
        cells = []
        for r in t["rows"]:
            k = r["token"]
            cells.append(f'<div class="pal-sw"><i class="chip" style="background:var(--{k})"></i>'
                         f'<div class="name"><code>--{k}</code> <span class="d">{esc(MEANING[k])}</span></div>'
                         f'<div class="val">{r["hex"]}</div><div class="val"><span class="unit">on bg</span> {r["bg"]:.2f} · <span class="unit">on surface</span> {r["surface"]:.2f}</div></div>')
        out.append(f'<div class="stage" data-theme="{name}"><div class="label"><span>{name}</span><span>categorical, in slot order</span></div>'
                   f'<div class="pal-grid">{"".join(cells)}</div></div>')
    # the honest margin: the lowest contrast of a mark on a ground, measured
    low = min((min((r["bg"], "the page ground, <code>--bg</code>"), (r["surface"], "the surface, <code>--surface</code>")), name, r["token"])
              for name in ("light", "dark") for r in m[name]["rows"])
    (cr, ground), theme, token = low
    margin = cr - MARK
    say = ("it passes the 3:1 floor with no margin" if margin < 0.05 else f"it passes the 3:1 floor by {margin:.2f}")
    note = (f'<p class="cap pal-margin">The lowest contrast of a mark is <code>--{token}</code> on {ground} in {theme}: '
            f'{cr:.2f}:1 ({cr:.4f} before rounding). {say[0].upper() + say[1:]}.</p>')
    return '<div class="pair">' + "".join(out) + "</div>" + note


def palette_measured(m):
    out = []
    for name in ("light", "dark"):
        t = m[name]
        rows = []
        for r in t["rows"]:
            ok = (min(r["bg"], r["surface"]) >= MARK and r["band"] and r["chroma"] and (r["token"] == "d-other" or r["state"][0] >= 15)
                  and (r["C"] < 0.05 or r["accent_hue"] >= ACCENT_HUE))
            rows.append(f'<tr><td><i class="chip" style="background:var(--{r["token"]})"></i><code>--{r["token"]}</code></td><td>{esc(DIMENSION[r["token"]])}: <span class="d">{esc(MEANING[r["token"]])}</span></td>'
                        f'<td class="d">{r["hex"]}</td><td class="num">{r["L"]:.3f}</td><td class="num">{r["C"]:.3f}</td><td class="num">{r["H"]:.0f}</td>'
                        f'<td class="num">{r["bg"]:.2f}</td><td class="num">{r["surface"]:.2f}</td>'
                        f'<td class="num">{r["state"][0]:.1f} <span class="unit">to --{r["state"][1]}</span></td>'
                        f'<td class="num">{r["accent_hue"]:.0f}°</td>'
                        f'<td class="{"pass" if ok else "fail"}">{PASS if ok else FAIL}</td></tr>')
        checks = []
        for what, v, (d, a, b), fl in t["checks"]:
            res = "" if fl is None else (f'<td class="pass">{PASS}</td>' if d >= fl else f'<td class="fail">{FAIL}</td>')
            if fl is None:
                res = '<td class="muted">reported</td>'
            checks.append(f'<tr><td>{what}</td><td>{VISION_NAME[v]}</td><td><code>--{a}</code> · <code>--{b}</code></td>'
                          f'<td class="num">{d:.1f}</td><td class="num">{"" if fl is None else f"{fl:g}"}</td>{res}</tr>')
        out.append(f'<div class="stage pal-theme" data-theme="{name}"><div class="label"><span>{name}: each colour, then the worst pairs</span><span>computed from tokens.css</span></div><div class="scroll-x"><table class="spec pal-tbl"><thead><tr><th>Token</th><th>Meaning</th><th>Value</th>'
                   f'<th class="num">L</th><th class="num">C</th><th class="num">H</th><th class="num">on bg</th><th class="num">on surface</th>'
                   f'<th class="num">nearest state, ΔE</th><th class="num">hue from accent</th><th>Result</th></tr></thead><tbody>{"".join(rows)}</tbody></table></div>'
                   f'<div class="scroll-x"><table class="spec pal-tbl"><thead><tr><th>Pairs</th><th>Vision</th><th>Worst pair</th><th class="num">ΔE</th>'
                   f'<th class="num">Floor</th><th>Result</th></tr></thead><tbody>{"".join(checks)}</tbody></table></div></div>')
        # the full matrices
        mats = []
        for v in VISIONS:
            fl = FLOOR[v]
            head = "".join(f'<th><i class="chip sm {"sim-" + v if v != "normal" else ""}" style="background:var(--{k})"></i></th>' for k in CAT)
            body = []
            for i, a in enumerate(CAT):
                cells = []
                for j, b in enumerate(CAT):
                    dv = t["mats"][v][i][j]
                    if dv is None:
                        cells.append('<td class="diag"></td>')
                    else:
                        cells.append(f'<td class="{"low" if dv < fl else ""}">{dv:.0f}</td>')
                body.append(f'<tr><th><i class="chip sm {"sim-" + v if v != "normal" else ""}" style="background:var(--{a})"></i></th>{"".join(cells)}</tr>')
            nlow = sum(1 for i in range(7) for j in range(i + 1, 7) if t["mats"][v][i][j] < fl)
            mats.append(f'<div class="pal-mat"><p><b>{VISION_NAME[v]}</b> <span class="muted">floor {fl:g}</span></p>'
                        f'<table><thead><tr><th></th>{head}</tr></thead><tbody>{"".join(body)}</tbody></table>'
                        f'<p class="muted">{nlow} of 21 pairs under the floor</p></div>')
        out.append(f'<div class="stage pal-mats" data-theme="{name}"><div class="label"><span>{name}: every pair, OKLab ΔE ×100</span><span>under the floor: marked</span></div><div class="pal-mat-row">{"".join(mats)}</div></div>')
    return "".join(out)


def palette_sim(m):
    filters = ""
    for v in ("protan", "deutan", "tritan"):
        mat = MACHADO[v]
        vals = " ".join(f"{x:.6f}" for row in mat for x in (row + [0, 0])) + " 0 0 0 1 0"
        vals = " ".join(f"{x:.6f}" for row in mat for x in (*row, 0, 0)) + " 0 0 0 1 0"
        filters += f'<filter id="sim-{v}" color-interpolation-filters="linearRGB"><feColorMatrix type="matrix" values="{vals}"/></filter>'
    defs = f'<svg class="sr" width="0" height="0" aria-hidden="true">{filters}</svg>'
    out = [defs]
    for name in ("light", "dark"):
        rows = []
        for v in VISIONS:
            chips = "".join(f'<i class="strip {"sim-" + v if v != "normal" else ""}" style="background:var(--{k})"></i>' for k in CAT)
            rows.append(f'<div class="pal-sim"><span>{VISION_NAME[v]}</span><div>{chips}</div></div>')
        ramp = "".join(f'<i class="strip" style="background:var(--{q})"></i>' for q in RAMP)
        out.append(f'<div class="stage" data-theme="{name}"><div class="label"><span>{name}</span><span>d1 … d6, d-other</span></div>{"".join(rows)}</div>')
    return '<div class="pair">' + "".join(out[1:]) + "</div>" + out[0]


def palette_ramp(m):
    out = []
    for name in ("light", "dark"):
        t = m[name]
        cells = []
        prev = None
        for r in t["ramp"]:      # one figure per line, so the captions of two steps never run together
            dl = "–" if prev is None else f'{abs(r["L"] - prev):.3f}'
            prev = r["L"]
            cells.append(f'<div class="pal-q"><div class="q {r["token"]}">{r["text"]:.1f}<span class="unit">:1</span></div>'
                         f'<div class="name"><code>--{r["token"]}</code></div><div class="val">{r["hex"]}</div>'
                         f'<div class="val"><span class="unit">L</span> {r["L"]:.3f}</div><div class="val"><span class="unit">ΔL</span> {dl}</div>'
                         f'<div class="val"><span class="unit">surface</span> {r["surface"]:.2f}</div>'
                         f'<div class="val"><span class="unit">bg</span> {r["bg"]:.2f}</div></div>')
        out.append(f'<div class="stage" data-theme="{name}"><div class="label"><span>{name}</span><span>sequential, one hue; the figure in each step is its text contrast</span></div>'
                   f'<div class="pal-ramp">{"".join(cells)}</div></div>')
    return '<div class="pair">' + "".join(out) + "</div>"


# =====================================================================================
# the figure: forms, key, numbers, source line
# =====================================================================================
FORMS = {
    "arrival": (arrival, lambda d, uid: arrival_parts(d)),
    "health": (health, health_parts),
    "series": (series, lambda d, uid: series_parts(d)),
    "columns": (columns, lambda d, uid: columns_parts(d)),
    "coverage": (coverage, lambda d, uid: coverage_parts(d)),
    "hist": (hist, lambda d, uid: hist_parts(d)),
    "rtt": (rtt, lambda d, uid: rtt_parts(d)),
    "rounds": (rounds, lambda d, uid: {}),
    "mini-gap": (mini_gap, None),
    "mini-arrival": (mini_arrival, None),
    "mini-cells": (mini_cells, None),
}
WHOLE = {   # forms that are one piece of HTML in every width
    "overlap": lambda d, uid: overlap_html(d),
    "meter": meter_html,
    "sparks": sparks_html,
    "state": state_fig,
}
PALETTE = {"palette-swatches": palette_swatches, "palette-measured": palette_measured,
           "palette-sim": palette_sim, "palette-ramp": palette_ramp}


def src_line(entry, name=""):
    """The source line: the views, "as of", the JSON link and the SQL, as the blocks of the web pages; then the mockup tag."""
    views = "".join(f"<span>{esc(v)}</span>" for v in entry.get("src", []))
    asof = entry.get("asof", D.ASOF)
    if (entry.get("form") == "state" and entry["data"]["kind"] == "error") or (isinstance(entry.get("data"), dict) and entry["data"].get("state") == "error"):
        asof_s = "<span>as of: no answer</span>"
    else:
        asof_s = f"<span>as of {esc(asof)}</span>"
    api = D.API.get(name) or D.API.get(entry.get("api", "")) or D.API.get(entry.get("form", ""))
    if api:
        href, sql = api
        if sql and "{day}" in sql:
            sql = sql.replace("{day}", f"{entry['data']['day']:%Y-%m-%d}")
        # href None: the API has no resource with these figures yet, so the chart has no JSON link
        link = (f'<a href="{esc(href)}">JSON</a>' if href else "") + (f"<details><summary>SQL</summary><pre>{esc(sql)}</pre></details>" if sql else "")
    else:
        link = '<a href="#">JSON</a>'
    return f'<div class="src">{views}{asof_s}{link}<span class="tag mock">mockup</span></div>'


def figure(name, counter):
    base, variant = name, "both"
    for suf in ("-wide", "-narrow"):
        if name.endswith(suf) and name[: -len(suf)] in D.CHARTS:
            base, variant = name[: -len(suf)], suf[1:]
    if base not in D.CHARTS:
        return None
    entry = D.CHARTS[base]
    form = entry["form"]
    uid = f"{counter}"
    if form.startswith("palette-"):
        body = PALETTE[form](measure())
        return f'<!-- palette-data -->\n<div class="chart-pal" data-chart="{name}">{body}</div>\n<!-- /palette-data -->'
    if form == "spark":            # a bare SVG for one table cell: the table holds the value and the source
        return spark(entry["data"], f"sp{counter}")
    if form in WHOLE:
        body = WHOLE[form](entry["data"], uid)
        return f'<figure class="chart" data-chart="{name}">{body}{src_line(entry, base)}</figure>'
    draw, parts_fn = FORMS[form]
    parts = parts_fn(entry["data"], uid) if parts_fn else {}
    pieces = []
    if variant in ("both", "wide"):
        pieces.append((f"{uid}w", False, "chart-w" if variant == "both" else "chart-only"))
    if variant in ("both", "narrow"):
        pieces.append((f"{uid}n", True, "chart-n" if variant == "both" else "chart-only"))
    svgs = "".join(f'<div class="{cls}">{draw(entry["data"], pid, nar)}</div>' for pid, nar, cls in pieces)
    if parts.get("key"):
        parts["key"] = parts["key"]
    key = parts.get("key", "")
    cap = f'<p class="chart-cap">{esc(parts["caption"])}</p>' if parts.get("caption") else ""
    tbl = (f'<details class="chart-nums"><summary>The numbers</summary>{parts["table"]}</details>' if parts.get("table") else "")
    src = src_line(entry, base) if parts_fn else ""
    return f'<figure class="chart" data-chart="{name}">{key}{svgs}{cap}{tbl}{src}</figure>'


MARK_RE = re.compile(r"(<!-- chart:([a-z0-9-]+) -->)(.*?)(<!-- /chart:\2 -->)", re.S)


def render_page(text):
    unknown = []
    counter = [0]

    def rep(mo):
        counter[0] += 1
        body = figure(mo.group(2), counter[0])
        if body is None:
            unknown.append(mo.group(2))
            return mo.group(0)
        return mo.group(1) + "\n" + body + "\n" + mo.group(4)
    return MARK_RE.sub(rep, text), unknown


ID_RE = re.compile(r'\sid="([^"]+)"')


def duplicate_ids(text):
    """Every id in a page is unique: the ids inside the chart blocks, against each other and the rest of the page."""
    inside = [i for mo in MARK_RE.finditer(text) for i in ID_RE.findall(mo.group(3))]
    outside = ID_RE.findall(MARK_RE.sub("", text))
    seen, dup = set(outside), []
    for i in inside:
        if i in seen:
            dup.append(i)
        seen.add(i)
    return sorted(set(dup))


def pages():
    return sorted(STUDY.glob("*.html")) + sorted((STUDY / "product").glob("*.html"))


def main(argv):
    if "--palette" in argv:
        return print_palette()
    if "--list" in argv:
        for k, v in D.CHARTS.items():
            print(f"{k:20} {v['form']}")
        return 0
    check = "--check" in argv
    stale, bad = [], []
    for p in pages():
        old = p.read_text()
        new, unknown = render_page(old)
        bad += [f"{p.relative_to(STUDY)}: unknown chart '{u_}'" for u_ in unknown]
        bad += [f"{p.relative_to(STUDY)}: id '{i}' is not unique" for i in duplicate_ids(new)]
        if new != old:
            if check:
                stale.append(str(p.relative_to(STUDY)))
            else:
                p.write_text(new)
                print("charts: wrote", p.relative_to(STUDY))
    for b in bad:
        print("charts:", b)
    if check and stale:
        print("charts: pages out of date, run python3 study/tools/charts.py: " + ", ".join(stale))
    return 1 if (bad or (check and stale)) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
